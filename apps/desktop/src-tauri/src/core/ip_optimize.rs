//! IP 优选(桌面端)。纯逻辑在 `jiojiopaw_core::config::{cf_ranges, ip_optimize}`;
//! 这里放要碰进程、网络、盘的那一段:绑网卡、测下载、WARP 握手与账号、经前置节点优选、任务存储、命令、跟随。
//! (Cloudflare IP 页、WARP 页与 `warp://` 导入都已删除,只留前置节点。)

/// / §4.6:WARP 账号的逐步自动注册与 WARP+ 授权码的自动绑定。
pub(crate) mod auto_register;
pub(crate) mod colo;
pub(crate) mod commands;
pub(crate) mod download;
pub(crate) mod follow;
pub(crate) mod licenses;
pub(crate) mod manage;
pub(crate) mod relay;
pub(crate) mod run;
pub(crate) mod store;
pub(crate) mod via_front;
pub(crate) mod warp;
pub(crate) mod warp_api;
pub(crate) mod warp_cmd;
pub(crate) mod warp_common;
pub(crate) mod wg;
