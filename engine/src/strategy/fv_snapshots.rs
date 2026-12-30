/// 全量 FV/Poly 快照采集器（v0.3.3-5m 新增）
/// 每个 BookTicker / PolyBookUpdate 事件都落盘，毫秒级时间戳，按 5 分钟窗口轮转。
/// 用途：后置 lead-lag 分析（FV 是否领先 Poly_p、领先多少 ms、偏差分布）。
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::strategy::snapshot_io::BackgroundWriter;

const MAX_WINDOWS: usize = 6;
const SNAPSHOT_DIR: &str = "fv_snapshots";

#[derive(Clone, Debug)]
pub struct FvRow {
    pub t_ms: i64,
    /// 'B' = Binance BookTicker, 'P' = Poly book update
    pub source: u8,
    pub binance_mid: f64,
    pub fv_up: f64,
    pub fv_down: f64,
    pub poly_up_bid: f64,
    pub poly_up_ask: f64,
    pub poly_down_bid: f64,
    pub poly_down_ask: f64,
    pub sigma: f64,
    pub iv_raw: f64,
    pub sigma_ema: f64,
    /// 'S' = steady, 'E' = excited
    pub market_state: u8,
    pub expiry_min: f64,
    pub strike: f64,
}

pub struct FvSnapshotWriter {
    buffer: Vec<FvRow>,
    current_window_end_ts: i64,
    output_dir: PathBuf,
    max_windows: usize,
    writer: BackgroundWriter,
}

impl FvSnapshotWriter {
    pub fn new() -> Self {
        let output_dir = PathBuf::from(SNAPSHOT_DIR);
        let _ = fs::create_dir_all(&output_dir);
        Self {
            buffer: Vec::with_capacity(8000),
            current_window_end_ts: 0,
            output_dir,
            max_windows: MAX_WINDOWS,
            writer: BackgroundWriter::new("fv-snapshots"),
        }
    }

    pub fn push(&mut self, window_end_ts: i64, row: FvRow) {
        if window_end_ts <= 0 {
            return;
        }
        if self.current_window_end_ts != 0 && window_end_ts != self.current_window_end_ts {
            self.flush_in_background();
        }
        self.current_window_end_ts = window_end_ts;
        self.buffer.push(row);
    }

    fn window_path(&self) -> PathBuf {
        self.output_dir
            .join(format!("fv_{}.csv", self.current_window_end_ts))
    }

    /// 窗口切换：把整窗缓冲交给后台线程落盘并轮转，策略线程只交换缓冲区
    fn flush_in_background(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let path = self.window_path();
        let next = Vec::with_capacity(self.buffer.capacity());
        let rows = std::mem::replace(&mut self.buffer, next);
        let output_dir = self.output_dir.clone();
        let max_windows = self.max_windows;
        self.writer.submit(move || {
            write_rows(&path, &rows);
            rotate(&output_dir, max_windows);
        });
    }

    /// 同步写出当前（未切换）窗口，仅在退出时使用
    fn flush(&mut self) {
        if self.current_window_end_ts <= 0 || self.buffer.is_empty() {
            return;
        }
        write_rows(&self.window_path(), &self.buffer);
    }
}

fn write_rows(path: &Path, rows: &[FvRow]) {
    let Ok(f) = fs::File::create(path) else {
        return;
    };
    let mut w = BufWriter::new(f);
    let _ = writeln!(
        w,
        "t_ms,source,binance_mid,fv_up,fv_down,poly_up_bid,poly_up_ask,poly_down_bid,poly_down_ask,sigma,iv_raw,sigma_ema,market_state,expiry_min,strike"
    );
    for r in rows {
        let src = if r.source == b'P' { 'P' } else { 'B' };
        let st = if r.market_state == b'E' { 'E' } else { 'S' };
        let _ = writeln!(
            w,
            "{},{},{:.4},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},{},{:.4},{:.4}",
            r.t_ms,
            src,
            r.binance_mid,
            r.fv_up,
            r.fv_down,
            r.poly_up_bid,
            r.poly_up_ask,
            r.poly_down_bid,
            r.poly_down_ask,
            r.sigma,
            r.iv_raw,
            r.sigma_ema,
            st,
            r.expiry_min,
            r.strike,
        );
    }
    let _ = w.flush();
}

/// 只保留最近 max_windows 个 fv_*.csv，删除更早的
fn rotate(output_dir: &Path, max_windows: usize) {
    let Ok(entries) = fs::read_dir(output_dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("fv_") && n.ends_with(".csv") {
                Some(n)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    while names.len() > max_windows {
        if let Some(old) = names.first() {
            let p = output_dir.join(old);
            let _ = fs::remove_file(p);
        }
        names.remove(0);
    }
}

impl Default for FvSnapshotWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FvSnapshotWriter {
    fn drop(&mut self) {
        self.writer.finish();
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t_ms: i64) -> FvRow {
        FvRow {
            t_ms,
            source: b'B',
            binance_mid: 96000.0,
            fv_up: 0.5,
            fv_down: 0.5,
            poly_up_bid: 0.49,
            poly_up_ask: 0.5,
            poly_down_bid: 0.49,
            poly_down_ask: 0.5,
            sigma: 0.6,
            iv_raw: 0.6,
            sigma_ema: 0.6,
            market_state: b'S',
            expiry_min: 2.5,
            strike: 96000.0,
        }
    }

    #[test]
    fn rollover_and_drop_persist_every_row_and_rotate() {
        let dir = std::env::temp_dir().join(format!("fv_snapshots_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut w = FvSnapshotWriter {
            buffer: Vec::new(),
            current_window_end_ts: 0,
            output_dir: dir.clone(),
            max_windows: 3,
            writer: BackgroundWriter::new("fv-test"),
        };
        // 5 次切换 + drop 时写出第 6 个窗口
        let win_ts = |win: i64| 1_770_000_000 + win * 300;
        for win in 1..=6i64 {
            for i in 0..100 {
                w.push(win_ts(win), row(win * 1000 + i));
            }
        }
        drop(w);

        // 轮转后保留 3 个已切换窗口，加上退出时写出的当前窗口（与原行为一致）
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [3, 4, 5, 6].map(|win| format!("fv_{}.csv", win_ts(win)))
        );
        for win in 3..=6i64 {
            let csv = fs::read_to_string(dir.join(format!("fv_{}.csv", win_ts(win)))).unwrap();
            let lines: Vec<_> = csv.lines().collect();
            assert_eq!(lines.len(), 101);
            for i in 0..100 {
                assert!(lines[i + 1].starts_with(&format!("{},", win * 1000 + i as i64)));
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
