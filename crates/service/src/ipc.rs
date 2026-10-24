//! 命名管道 IPC(§二 ipc)——(a) 请求分发纯逻辑 + (b) 管道服务端。
//!
//! **模块级 cfg 网关(§校正·承 S4-a)**:[`dispatch`] 是纯逻辑(仅 proto/state/error 类型),跨平台 `cargo test`
//! 可证,不加网关;[`server`] 是命名管道 accept 循环 + `ReadFile`/`WriteFile` + impersonation 调用,windows-only。

pub mod dispatch;
// (b) overlapped IO 原语单一审计副本(server accept 循环 + B3 核控制管道客户端共享·windows-only)。
#[cfg(windows)]
pub mod delay_server;
#[cfg(windows)]
pub mod overlapped;
#[cfg(windows)]
pub mod server;
// ⭐ macOS 的三条 Unix domain socket 服务端(控制 + 测速 + 取消)。
#[cfg(target_os = "macos")]
pub mod unix_server;
