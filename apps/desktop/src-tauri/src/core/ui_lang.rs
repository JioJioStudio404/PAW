//! 后端需要知道的那一点界面语言:macOS 安装 / 卸载系统组件时授权框上的提示语。
//!
//! 以前提示语写死中文(「JioJio PAW 要安装一个后台服务。」),英文界面也弹中文、措辞口语、叫法与界面的
//! 「系统组件」不一致。前端在启动与切换语言时调 `set_ui_language`;没调过 ⇒ 按中文。
//!
//! ⚠ 提示语只经 argv 传给常量提权脚本(`service_ipc::ELEVATE_SCRIPT` 的 `with prompt thePrompt`),
//! 不进入 AppleScript 源码 —— `check-mac-privileged-shell` 判据 9 的形状不变。

use std::sync::atomic::{AtomicBool, Ordering};

/// true = 英文界面。
static ENGLISH: AtomicBool = AtomicBool::new(false);

/// 前端告诉后端当前界面语言(`zh` / `en`;其它值按中文)。
#[tauri::command(async)]
pub fn set_ui_language(lang: String) {
    ENGLISH.store(lang.trim().eq_ignore_ascii_case("en"), Ordering::Relaxed);
}

/// 要管理员授权的场合(macOS 授权框上的提示语)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "只有 macOS 的授权框用;文案测试在各平台都跑")
)]
pub(crate) enum ElevationPrompt {
    ServiceInstall,
    ServiceUninstall,
}

/// 按当前界面语言给出授权框提示语。
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "只有 macOS 的授权框用;文案测试在各平台都跑")
)]
pub(crate) fn elevation_prompt(kind: ElevationPrompt) -> &'static str {
    prompt_for(kind, ENGLISH.load(Ordering::Relaxed))
}

const fn prompt_for(kind: ElevationPrompt, english: bool) -> &'static str {
    match (kind, english) {
        (ElevationPrompt::ServiceInstall, false) => {
            "爪爪需要安装系统组件，安装后开关 TUN 无需再输入密码。"
        }
        (ElevationPrompt::ServiceInstall, true) => {
            "PAW needs to install a system component. After that, turning TUN on or off no longer asks for a password."
        }
        (ElevationPrompt::ServiceUninstall, false) => "爪爪需要卸载系统组件。",
        (ElevationPrompt::ServiceUninstall, true) => {
            "PAW needs to uninstall its system component."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [ElevationPrompt; 2] = [
        ElevationPrompt::ServiceInstall,
        ElevationPrompt::ServiceUninstall,
    ];

    #[test]
    fn prompts_follow_the_ui_language_and_name_the_system_component() {
        for kind in KINDS {
            let zh = prompt_for(kind, false);
            let en = prompt_for(kind, true);
            assert!(zh.starts_with("爪爪") && en.starts_with("PAW "));
            // 中文用全角标点、叫「系统组件」;不再出现口语的「后台服务」与半角逗号
            assert!(
                zh.contains("系统组件") && !zh.contains("后台服务") && !zh.contains(','),
                "{zh}"
            );
            assert!(en.contains("system component") && en.is_ascii(), "{en}");
        }
    }

    #[test]
    fn set_ui_language_switches_the_prompt() {
        set_ui_language("en".to_owned());
        assert!(elevation_prompt(ElevationPrompt::ServiceInstall).contains("needs to install"));
        set_ui_language("zh".to_owned());
        assert!(elevation_prompt(ElevationPrompt::ServiceInstall).contains("需要安装"));
        set_ui_language("fr".to_owned());
        assert!(elevation_prompt(ElevationPrompt::ServiceUninstall).contains("需要卸载"));
    }
}
