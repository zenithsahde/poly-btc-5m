//! 快照落盘后台线程：窗口切换时把整窗 CSV 写盘移出策略热路径。
//!
//! 任务按提交顺序串行执行。Drop 时先排空队列再返回，保证退出前已提交的窗口全部落盘。
use std::sync::mpsc::{channel, Sender};
use std::thread::{Builder, JoinHandle};

type Job = Box<dyn FnOnce() + Send + 'static>;

pub struct BackgroundWriter {
    tx: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
}

impl BackgroundWriter {
    pub fn new(name: &str) -> Self {
        let (tx, rx) = channel::<Job>();
        let worker = Builder::new().name(name.to_string()).spawn(move || {
            for job in rx {
                job();
            }
        });
        match worker {
            Ok(handle) => Self {
                tx: Some(tx),
                worker: Some(handle),
            },
            Err(e) => {
                tracing::warn!("{name}: 后台线程启动失败，退回同步落盘: {e}");
                Self {
                    tx: None,
                    worker: None,
                }
            }
        }
    }

    /// 提交任务；后台线程不可用时在当前线程同步执行，不丢数据。
    pub fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let job: Job = Box::new(job);
        match &self.tx {
            Some(tx) => {
                if let Err(e) = tx.send(job) {
                    (e.0)();
                }
            }
            None => job(),
        }
    }

    /// 关闭队列并等待已提交任务全部完成。
    pub fn finish(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BackgroundWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn runs_jobs_in_order_and_drains_on_finish() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut w = BackgroundWriter::new("test");
        for i in 0..5 {
            let seen = Arc::clone(&seen);
            w.submit(move || {
                std::thread::sleep(Duration::from_millis(2));
                seen.lock().unwrap().push(i);
            });
        }
        w.finish();
        assert_eq!(*seen.lock().unwrap(), [0, 1, 2, 3, 4]);

        // finish 之后退回同步执行，不丢任务
        let seen2 = Arc::clone(&seen);
        w.submit(move || seen2.lock().unwrap().push(5));
        assert_eq!(seen.lock().unwrap().last(), Some(&5));
    }
}
