//! `smart_state.rs` - 异步持久化层，复用 `clash_prism_smart` 数据模型
//!
//! 设计约束:
//! - IPC 命令立即返回 (非阻塞)
//! - 数据可靠持久化 (崩溃可恢复)
//! - 无定时器、无退出 flush
//! - 完全兼容 `clash_prism_smart::NodeHistory`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clash_prism_smart::history::{LatencyRecord, NodeHistory};
use dashmap::DashMap;
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Serialize, Serializer};
use tokio::sync::mpsc;

// ═════════════════════════════════════════════════════════════════════════════
// 1. WAL 记录格式
// ═════════════════════════════════════════════════════════════════════════════

/// 变更记录 (WAL 格式)
///
/// - `Update`: 记录节点评分
/// - `Clear`: 清空所有历史（不写入 WAL，只用于后台任务信号）
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ChangeRecord {
    Update {
        node_name: String,
        latency_ms: f64,
        success: bool,
        /// 用于去重和时序判断
        timestamp: i64,
    },
    /// 清空信号（不序列化到 WAL）
    #[serde(skip)]
    Clear,
}

struct HistorySnapshot<'a>(&'a [(String, NodeHistory)]);

impl Serialize for HistorySnapshot<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (node_name, history) in self.0 {
            map.serialize_entry(node_name, history)?;
        }
        map.end()
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. 配置
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug)]
pub struct SmartStateConfig {
    /// 触发主文件刷新的变更阈值
    pub flush_threshold: usize,
    /// WAL 文件路径
    pub wal_path: PathBuf,
    /// 主数据文件路径
    pub data_path: PathBuf,
}

impl SmartStateConfig {
    #[must_use]
    pub fn new(prism_dir: &Path) -> Self {
        Self {
            flush_threshold: 10,
            wal_path: prism_dir.join("smart_history.wal"),
            data_path: prism_dir.join("smart_history.json"),
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. 核心状态
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone)]
pub struct SmartState {
    /// 无锁并发哈希表，存储 `clash_prism_smart::NodeHistory`
    histories: Arc<DashMap<String, NodeHistory>>,
    /// 变更发送通道 (bounded，背压保护)
    tx: mpsc::Sender<ChangeRecord>,
}

// ═════════════════════════════════════════════════════════════════════════════
// NaN-tolerant deserialization (smart_history.json round-trip)
// ═════════════════════════════════════════════════════════════════════════════
//
// `clash_prism_smart::NodeHistory` uses bare `f64` for derived stats (`p90_latency`,
// `latency_stddev`) and per-record `latency_ms`, which legitimately become `f64::NAN`
// when a node has no successful probes. `serde_json` writes NaN as JSON `null`, but the
// crate's derived `Deserialize` rejects `null` for an `f64` — so a SINGLE such node made
// the entire `smart_history.json` unparseable, discarding ALL scoring history on that
// startup ("starting fresh"). These shadow types map `null → NaN` on read, giving a
// lossless NaN round-trip. The scorer already treats NaN as worst-case latency/stability
// (see `SmartScorer::score_at`), so no semantics are lost.

/// serde_json encodes non-finite floats (NaN/±Inf) as `null`; map that back to `f64::NAN`.
fn de_f64_nan_tolerant<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<f64>::deserialize(deserializer)?.unwrap_or(f64::NAN))
}

/// success_rate is never NaN when written (it is a ratio or the neutral 0.5); if a
/// corrupt file still carries `null`, fall back to the crate's neutral prior (0.5)
/// rather than NaN — a NaN success_rate would poison the weighted score.
fn de_f64_neutral_success<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<f64>::deserialize(deserializer)?.unwrap_or(0.5))
}

fn shadow_nan() -> f64 {
    f64::NAN
}

fn shadow_neutral_success() -> f64 {
    0.5
}

fn shadow_default_max_records() -> usize {
    1000
}

/// Read-side mirror of `clash_prism_smart::history::LatencyRecord` with NaN-tolerant latency.
#[derive(Deserialize)]
struct LatencyRecordShadow {
    timestamp: chrono::DateTime<chrono::Utc>,
    #[serde(default = "shadow_nan", deserialize_with = "de_f64_nan_tolerant")]
    latency_ms: f64,
    #[serde(default)]
    success: bool,
}

impl From<LatencyRecordShadow> for LatencyRecord {
    fn from(s: LatencyRecordShadow) -> Self {
        Self {
            timestamp: s.timestamp,
            latency_ms: s.latency_ms,
            success: s.success,
        }
    }
}

/// Read-side mirror of `clash_prism_smart::history::NodeHistory` with NaN-tolerant floats.
#[derive(Deserialize)]
struct NodeHistoryShadow {
    name: String,
    #[serde(default)]
    latency_records: Vec<LatencyRecordShadow>,
    #[serde(
        default = "shadow_neutral_success",
        deserialize_with = "de_f64_neutral_success"
    )]
    success_rate: f64,
    #[serde(default = "shadow_nan", deserialize_with = "de_f64_nan_tolerant")]
    p90_latency: f64,
    #[serde(default = "shadow_nan", deserialize_with = "de_f64_nan_tolerant")]
    latency_stddev: f64,
    last_test: chrono::DateTime<chrono::Utc>,
    #[serde(default = "shadow_default_max_records")]
    max_records: usize,
}

impl From<NodeHistoryShadow> for NodeHistory {
    fn from(s: NodeHistoryShadow) -> Self {
        Self {
            name: s.name,
            latency_records: s
                .latency_records
                .into_iter()
                .map(LatencyRecord::from)
                .collect(),
            success_rate: s.success_rate,
            p90_latency: s.p90_latency,
            latency_stddev: s.latency_stddev,
            last_test: s.last_test,
            max_records: s.max_records,
        }
    }
}

impl SmartState {
    /// 初始化 `SmartState`
    pub async fn init(config: SmartStateConfig) -> Result<Self, String> {
        // 启动恢复
        let recovered = Self::recover(&config).await?;
        let histories = Arc::new(recovered);

        // 创建 bounded 通道 (容量 1024，应对高负载突发)
        let (tx, rx) = mpsc::channel(1024);

        // 启动后台写入任务
        let bg_histories = Arc::clone(&histories);
        let bg_config = config.clone();
        tokio::spawn(Self::writer_task(bg_config, bg_histories, rx));

        Ok(Self { histories, tx })
    }

    /// 崩溃恢复
    async fn recover(config: &SmartStateConfig) -> Result<DashMap<String, NodeHistory>, String> {
        let histories: DashMap<String, NodeHistory> = DashMap::new();

        // 1. 加载主数据文件 (clash_prism_smart::NodeHistory 格式)
        let main_file_timestamp = if config.data_path.exists() {
            let data = tokio::fs::read_to_string(&config.data_path)
                .await
                .map_err(|e| format!("Failed to read data file: {e}"))?;

            // Parse via NaN-tolerant shadow types so a node with NaN stats (serialized as
            // `null`) no longer wipes the whole history on load. See the shadow-type block above.
            let loaded: BTreeMap<String, NodeHistory> =
                serde_json::from_str::<BTreeMap<String, NodeHistoryShadow>>(&data)
                    .map(|m| {
                        m.into_iter()
                            .map(|(k, v)| (k, NodeHistory::from(v)))
                            .collect()
                    })
                    .unwrap_or_else(|e| {
                        emit_warn!(
                            Smart,
                            SMART_SELECT_FAILED,
                            "[smart_state] Failed to parse smart_history.json: {e}, starting fresh"
                        );
                        BTreeMap::new()
                    });

            // 找出主文件中最新记录的时间戳，用于 WAL 去重
            // 优化：只检查每个节点的最后一条记录（记录按时间顺序追加）
            let max_ts = loaded
                .values()
                .filter_map(|h| h.latency_records.back())
                .map(|r| r.timestamp.timestamp_millis())
                .max();

            for (k, v) in loaded {
                histories.insert(k, v);
            }
            max_ts
        } else {
            None
        };

        // 2. 重放 WAL (使用 BufReader 逐行读取，避免大文件内存问题)
        // 只重放比主文件更新的记录，避免重复
        if config.wal_path.exists() {
            use tokio::io::AsyncBufReadExt as _;

            let file = tokio::fs::File::open(&config.wal_path)
                .await
                .map_err(|e| format!("Failed to open WAL: {e}"))?;
            let reader = tokio::io::BufReader::new(file);
            let mut lines = reader.lines();

            loop {
                match lines.next_line().await {
                    Ok(Some(l)) if !l.is_empty() => {
                        if let Ok(record) = serde_json::from_str::<ChangeRecord>(&l) {
                            // 去重：只应用比主文件更新的记录
                            if let Some(cutoff_ts) = main_file_timestamp {
                                if let ChangeRecord::Update { timestamp, .. } = &record {
                                    if *timestamp <= cutoff_ts {
                                        continue; // 跳过已存在的记录
                                    }
                                }
                            }
                            Self::apply_record(&histories, &record);
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        emit_error!(
                            Smart,
                            SMART_SELECT_FAILED,
                            "WAL read error: {e}, stopping replay"
                        );
                        break;
                    }
                }
            }

            // 重放完成后立即刷新主文件（只有成功才删除 WAL）
            if Self::flush_main(&histories, &config.data_path)
                .await
                .is_ok()
            {
                let _ = tokio::fs::remove_file(&config.wal_path).await;
            }
        }

        Ok(histories)
    }

    /// 应用单条记录到内存 (使用 `NodeHistory::add_record`)
    fn apply_record(histories: &DashMap<String, NodeHistory>, record: &ChangeRecord) {
        match record {
            ChangeRecord::Update {
                node_name,
                latency_ms,
                success,
                ..
            } => {
                let mut entry = histories
                    .entry(node_name.clone())
                    .or_insert_with(|| NodeHistory::new(node_name));
                entry.add_record(*latency_ms, *success);
            }
            ChangeRecord::Clear => {
                // Clear 不会出现在 WAL 中，这里忽略
            }
        }
    }

    /// 后台写入任务 (无定时器，纯事件驱动)
    async fn writer_task(
        config: SmartStateConfig,
        histories: Arc<DashMap<String, NodeHistory>>,
        mut rx: mpsc::Receiver<ChangeRecord>,
    ) {
        let mut pending_count = 0usize;

        // 保持 WAL 文件句柄打开，避免重复打开文件
        let mut wal_file = match Self::open_wal_file(&config.wal_path).await {
            Ok(f) => Some(f),
            Err(e) => {
                emit_warn!(
                    Smart,
                    SMART_SELECT_FAILED,
                    "Failed to open WAL file: {e}, crash recovery disabled"
                );
                None
            }
        };

        while let Some(record) = rx.recv().await {
            match record {
                ChangeRecord::Update { .. } => {
                    // 1. 立即追加到 WAL (崩溃安全)
                    if let Some(ref mut file) = wal_file {
                        if let Err(e) = Self::append_wal_to_file(file, &record).await {
                            emit_warn!(Smart, SMART_SELECT_FAILED, "WAL append failed: {e}");
                        }
                    }

                    pending_count += 1;

                    // 2. 阈值触发刷新
                    if pending_count >= config.flush_threshold {
                        if Self::flush_main(&histories, &config.data_path)
                            .await
                            .is_ok()
                        {
                            // 只有 flush 成功才删除 WAL
                            // Windows 需要先关闭文件句柄才能删除
                            drop(wal_file);
                            if let Err(e) = tokio::fs::remove_file(&config.wal_path).await {
                                emit_warn!(Smart, SMART_SELECT_FAILED, "WAL remove failed: {e}");
                            }
                            // 重新打开 WAL 文件
                            wal_file = Self::open_wal_file(&config.wal_path).await.ok();
                        } else {
                            emit_warn!(
                                Smart,
                                SMART_SELECT_FAILED,
                                "Flush failed, keeping WAL for recovery"
                            );
                        }
                        pending_count = 0;
                    }
                }
                ChangeRecord::Clear => {
                    // 清空内存和磁盘文件（在后台任务中执行，避免竞态）
                    histories.clear();
                    // Windows 需要先关闭文件句柄才能删除
                    drop(wal_file);
                    let _ = tokio::fs::remove_file(&config.wal_path).await;
                    let _ = tokio::fs::remove_file(&config.data_path).await;
                    // 重新打开 WAL 文件
                    wal_file = Self::open_wal_file(&config.wal_path).await.ok();
                    pending_count = 0;
                }
            }
        }

        // 通道关闭时刷出剩余数据
        if pending_count > 0
            && Self::flush_main(&histories, &config.data_path)
                .await
                .is_ok()
        {
            // Windows 需要先关闭文件句柄才能删除
            drop(wal_file);
            let _ = tokio::fs::remove_file(&config.wal_path).await;
        }
    }

    /// 打开 WAL 文件（用于保持句柄）
    async fn open_wal_file(wal_path: &Path) -> Result<tokio::fs::File, String> {
        tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(wal_path)
            .await
            .map_err(|e| e.to_string())
    }

    /// 追加记录到已打开的 WAL 文件
    ///
    /// 注意：不调用 `sync_data()`，依赖 OS 缓冲区和定期 flush 保证持久化
    /// 如需强制同步，可在 `flush_main` 后统一 sync
    async fn append_wal_to_file(
        file: &mut tokio::fs::File,
        record: &ChangeRecord,
    ) -> Result<(), String> {
        let line = serde_json::to_string(record).map_err(|e| e.to_string())?;

        use tokio::io::AsyncWriteExt as _;
        file.write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        file.write_all(b"\n").await.map_err(|e| e.to_string())?;
        // 移除每记录的 fsync，避免性能瓶颈
        // file.sync_data().await.map_err(|e| e.to_string())?;

        Ok(())
    }

    /// 刷新主数据文件
    async fn flush_main(
        histories: &DashMap<String, NodeHistory>,
        data_path: &Path,
    ) -> Result<(), String> {
        let mut snapshot: Vec<(String, NodeHistory)> = histories
            .iter()
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect();
        snapshot.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        let json = serde_json::to_vec(&HistorySnapshot(&snapshot)).map_err(|e| e.to_string())?;

        // 原子写入：创建文件 → 写入 → sync → rename
        let temp_path = data_path.with_extension("tmp");
        let mut file = tokio::fs::File::create(&temp_path)
            .await
            .map_err(|e| e.to_string())?;
        use tokio::io::AsyncWriteExt as _;
        file.write_all(&json).await.map_err(|e| e.to_string())?;
        file.sync_all().await.map_err(|e| e.to_string())?;
        drop(file);
        tokio::fs::rename(&temp_path, data_path)
            .await
            .map_err(|e| e.to_string())?;

        Ok(())
    }

    // ═════════════════════════════════════════════════════════════════════════
    // 4. 公开 API
    // ═════════════════════════════════════════════════════════════════════════

    /// 记录节点评分 (非阻塞，立即返回)
    ///
    /// 只负责记录数据到内存和 WAL，评分计算由调用方使用 `SmartScorer` 完成
    /// 这样可以确保评分时使用最新的 smart.toml 配置（权重等）
    pub fn record(&self, node_name: &str, latency_ms: f64, success: bool) -> Result<(), String> {
        let timestamp = chrono::Utc::now().timestamp_millis();

        // 更新内存 (使用 clash_prism_smart::NodeHistory)
        let mut entry = self
            .histories
            .entry(node_name.to_owned())
            .or_insert_with(|| NodeHistory::new(node_name));
        entry.add_record(latency_ms, success);
        drop(entry);

        // 发送变更到后台 (try_send，背压保护)
        let record = ChangeRecord::Update {
            node_name: node_name.to_owned(),
            latency_ms,
            success,
            timestamp,
        };

        // try_send: 满了就丢弃，打印警告
        if let Err(e) = self.tx.try_send(record) {
            emit_error!(
                Smart,
                SMART_SELECT_FAILED,
                "Failed to queue record for persistence: {e}"
            );
        }

        Ok(())
    }

    /// 获取节点历史 (返回 `clash_prism_smart::NodeHistory`)
    #[must_use]
    pub fn get_history(&self, node_name: &str) -> Option<NodeHistory> {
        self.histories.get(node_name).map(|e| e.clone())
    }

    /// 获取所有历史 (返回兼容的 `BTreeMap`)
    #[must_use]
    pub fn get_all_histories(&self) -> BTreeMap<String, NodeHistory> {
        self.histories
            .iter()
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect()
    }

    /// 获取所有历史 (返回 `Vec`，避免 clone key)
    #[must_use]
    pub fn get_histories_vec(&self) -> Vec<NodeHistory> {
        self.histories.iter().map(|e| e.value().clone()).collect()
    }

    /// 清空所有历史数据（同步清空内存，异步删除磁盘文件）
    pub fn clear(&self) {
        // 立即清空内存
        self.histories.clear();
        // 发送 Clear 信号到后台任务删除磁盘文件
        if let Err(e) = self.tx.try_send(ChangeRecord::Clear) {
            emit_error!(
                Smart,
                SMART_SELECT_FAILED,
                "Failed to send clear signal: {e}"
            );
        }
    }

    /// 裁剪历史数据到指定最大记录数
    pub fn trim(&self, max_records: usize) {
        for mut entry in self.histories.iter_mut() {
            entry.trim(max_records);
        }
    }
}

// Include comprehensive tests
#[cfg(test)]
#[path = "smart_state_tests.rs"]
mod smart_state_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod nan_roundtrip_tests {
    use super::*;

    #[test]
    fn null_floats_deserialize_to_nan_instead_of_wiping_history() {
        // Mirrors what serde_json writes when a NodeHistory holds NaN (a node with no
        // successful probes): p90_latency / latency_stddev / a failed record's latency_ms
        // all become `null`. Before the fix this failed the whole-map parse and discarded
        // ALL history; now nulls round-trip back to NaN and the map parses.
        let json = r#"{
            "node-a": {
                "name": "node-a",
                "latency_records": [
                    {"timestamp":"2026-07-11T00:00:00Z","latency_ms":null,"success":false},
                    {"timestamp":"2026-07-11T00:00:01Z","latency_ms":42.5,"success":true}
                ],
                "success_rate": 0.0,
                "p90_latency": null,
                "latency_stddev": null,
                "last_test": "2026-07-11T00:00:01Z",
                "max_records": 1000
            },
            "node-b": {
                "name": "node-b",
                "latency_records": [],
                "success_rate": 0.87,
                "p90_latency": 55.0,
                "latency_stddev": 12.0,
                "last_test": "2026-07-11T00:00:01Z",
                "max_records": 1000
            }
        }"#;

        let parsed: BTreeMap<String, NodeHistoryShadow> =
            serde_json::from_str(json).expect("null stats must not fail the parse");
        let histories: BTreeMap<String, NodeHistory> =
            parsed.into_iter().map(|(k, v)| (k, v.into())).collect();

        // Both nodes survived (no wipe).
        assert_eq!(histories.len(), 2);

        let a = &histories["node-a"];
        assert!(
            a.p90_latency.is_nan(),
            "null p90_latency must restore to NaN"
        );
        assert!(
            a.latency_stddev.is_nan(),
            "null latency_stddev must restore to NaN"
        );
        assert!(
            a.latency_records[0].latency_ms.is_nan(),
            "null latency_ms must restore to NaN"
        );
        assert_eq!(a.latency_records[1].latency_ms, 42.5);
        assert_eq!(a.success_rate, 0.0);

        // Finite values pass through untouched.
        let b = &histories["node-b"];
        assert_eq!(b.p90_latency, 55.0);
        assert_eq!(b.latency_stddev, 12.0);
        assert!((b.success_rate - 0.87).abs() < 1e-9);
    }
}
