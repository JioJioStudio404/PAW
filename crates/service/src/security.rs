//! 安全机制模块(§五 S7):DACL / 命名管道 / 调用方鉴权 / secret / 防重放。
//!
//! **模块文件命名(§校正)**:本仓 lint `mod_module_files = "deny"` **禁止 `mod.rs`**,故本模块用
//! `security.rs`(本文件)+ `security/` 子目录的「2018 风格」,**不是**设计稿目录树画的
//! `security/mod.rs`(那是笔误,与 lint 冲突)。同理 `core`/`ipc`/`install` 均用 `foo.rs` + `foo/`。
//!
//! **模块级 cfg 网关(§校正·承 S4-a)**:施工图 §五「非 windows 策略」原拟对整个 `service` crate 加
//! `#![cfg(target_os = "windows")]`。实施改为**模块级** cfg:纯逻辑 (a) 层([`replay`] 的
//! `NonceCache`/`verify_envelope`,以及 crate 根的 [`error`](crate::error)/`state`/`trust`/`version`/
//! `update_core`)**不加网关、跨平台可编可测**,只有 (b) 层 OS 绑定子模块(`dacl`/`pipe`/`caller`/`secret`
//! 的 Win32 实现)带 `#[cfg(windows)]`。理由:(a) 层是安全关键 fail-closed 逻辑,保持三平台 CI `cargo test`
//! 覆盖严格优于「非 win 整体空壳」;windows-sys 属 `[target.'cfg(windows)'.dependencies]`,故非 win 平台
//! 这些 OS 子模块连同其符号一并缺席,不产生「缺符号」编译错误——切分自洽。

pub mod replay;

// ⭐ `ipc.key` 生成 / 编解码 / 读取(平台无关;Windows 与 macOS 服务共用一份)。
#[cfg(any(windows, target_os = "macos"))]
pub mod key_codec;
// ⭐ ①③:macOS 的密钥落盘(属主 + 权限位)与对端 uid 鉴权。
#[cfg(target_os = "macos")]
pub mod secret_mac;
#[cfg(target_os = "macos")]
pub mod unix_peer;

// —— P1b (b) 层 OS 绑定子模块(windows-only,逐步接入)——
#[cfg(windows)]
pub mod caller; // P1b.5 authenticate_client(impersonation 链)
#[cfg(windows)]
pub mod dacl; // P1b.3 build_dacl / well_known_sid / AceSpec
#[cfg(windows)]
pub mod pipe; // P1b.4 create_secured_pipe
#[cfg(windows)]
pub mod secret;
#[cfg(windows)]
pub mod sids; // P1b.4 AuthorizedSids / is_authorized(§二树未列·pipe+caller 共享·§校正) // P1b.6 ipc.key 生成/读写 + DACL
