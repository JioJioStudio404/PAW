//! 控制面键族的**全仓唯一定义**(M26)——纯逻辑,跨平台 `cargo test` 可证。
//!
//! # 为什么这份清单必须共享
//!
//! 「哪些顶层键归应用所有、订阅一律不得触碰」是一条**安全策略**,而本仓有**两条**装配路径:
//!
//! | 路径 | 谁在跑核 | 装配入口 |
//! |---|---|---|
//! | sidecar | 当前用户 | `apps/desktop/.../core_process.rs::prepare_runtime_config` |
//! | service | `LocalSystem` | `crates/service/src/sanitize.rs::sanitize_for_service` |
//!
//! 服务侧很早就把整族键剥干净了;**sidecar 侧长期只覆盖了 `external-controller` 与 `secret` 两个键**
//! —— 而 `prepare_runtime_config` 的注释却写着「Mirrors service-mode `sanitize.rs`」。
//! 那句「mirrors」在写下时就不成立:同族的 `-unix` / `-pipe` / `-tls` / `-cors`、
//! `external-doh-server`、`external-ui*`、`listeners` **一个都没删**,订阅照样能加。
//!
//! 这是「sidecar 也要夺回控制面」的实质;`geo-*` 三键是它的一个子集,已单独收口
//! (见 [`super::geo_assets`])。**同一形状在本仓已是第四次**(R1 死实现掩护真实现、
//! 两套去重、朴素扫描器、本条)——所以这里放的是**定义**,不是又一份副本。
//!
//! # 两条路径为什么可以共用同一份清单
//!
//! 因为语义是「**先全删,再由本路径注入自己的**」:
//! - sidecar 删完注 `external-controller: 127.0.0.1:<app port>` + 自己的 `secret`;
//! - service 删完注 `external-controller-pipe: <SYSTEM-DACL 管道>` + 服务独占 `secret`。
//!
//! 两边注入的东西不同,**要清掉的东西完全相同** —— 那正是可以共享的部分。
//!
//! ⚠ **顺序约束**:剥离必须发生在本路径注入自己的控制面**之前**。反过来会把应用自己
//! 刚写进去的值一起删掉。两条路径各有一条守卫盯着这个顺序。

use serde_yaml::{Mapping, Value};

/// 订阅**一律不得携带**的顶层键。删除后由各装配路径注入自己的控制面。
///
/// 四族:
/// 1. **控制面**(`external-controller*` + `secret` + `external-doh-server`)——
///    订阅若能重定位/额外开一个控制端点,就等于绕过应用对核的独占;
/// 2. **external-ui**(`external-ui` / `-url` / `-name`)——
///    让核把任意目录当 web root 对外服务(服务模式下更是 SYSTEM 读盘面);
/// 3. **geo 数据源**(`geox-url` / `geo-update-interval` / `geodata-loader`)——
///    订阅指定分流数据来源,实测会静默下载并覆写随包分发的 `geoip.metadb`
///    (发布收口-01 §6.2/§6.3;另见 [`super::geo_assets::harden_geo_source`],
///    它额外强制 `geo-auto-update: false`);
/// 4. **listeners** —— 订阅可凭它开出额外入站端口,绕过 `allow-lan` 等姿态设置;
///    服务模式下还能用 `listeners[].type: tun` 绕过 `tun.enable` 复核。
///
/// ⛔ **这份清单只能长,不能短。** 少一个键就少堵一条订阅可走的路;
/// 删键前必须先说明「为什么订阅拥有它是安全的」。
pub const STRIPPED_TOP_KEYS: &[&str] = &[
    "external-controller",
    "external-controller-unix",
    "external-controller-pipe",
    "external-controller-tls",
    "external-controller-cors",
    "external-doh-server",
    "secret",
    "external-ui",
    "external-ui-url",
    "external-ui-name",
    "geox-url",
    "geo-update-interval",
    "geodata-loader",
    "listeners",
    // `listeners` 的旧写法 —— 同样是订阅自带的入站服务器,同样不经「允许局域网」
    // (mihomo `config.go` 的 `tuic-server` / `ss-config` / `vmess-config`)。只剥 `listeners` 等于留了后门。
    "tuic-server",
    "ss-config",
    "vmess-config",
];

/// 从候选配置的顶层剥掉 [`STRIPPED_TOP_KEYS`] 的每一个键。
///
/// 幂等,且**只碰顶层** —— 嵌在 `proxies[]` / `proxy-groups[]` 里的同名字段与本函数无关
/// (那些是节点属性,不是控制面)。
///
/// 调用方随后注入自己的控制面;见模块头的顺序约束。
pub fn strip_control_plane_keys(mapping: &mut Mapping) {
    for key in STRIPPED_TOP_KEYS {
        mapping.remove(Value::String((*key).to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::{strip_control_plane_keys, STRIPPED_TOP_KEYS};
    use serde_yaml::{Mapping, Value};

    fn map_of(yaml: &str) -> Mapping {
        match serde_yaml::from_str::<Value>(yaml).expect("test yaml parses") {
            Value::Mapping(m) => m,
            other => panic!("expected mapping, got {other:?}"),
        }
    }

    fn get<'a>(m: &'a Mapping, key: &str) -> Option<&'a Value> {
        m.get(Value::String(key.to_owned()))
    }

    /// ⭐ 核心判据:订阅写的**整族**控制面键必须全部消失,不是只消失 `external-controller`。
    #[test]
    fn every_stripped_key_is_removed() {
        let mut m = map_of(
            "external-controller: '0.0.0.0:9990'\n\
             external-controller-unix: /tmp/evil.sock\n\
             external-controller-pipe: '\\\\.\\pipe\\evil'\n\
             external-controller-tls: '0.0.0.0:9991'\n\
             external-controller-cors:\n  allow-origins: ['*']\n\
             external-doh-server: /dns-query\n\
             secret: attacker-chosen\n\
             external-ui: C:\\Windows\n\
             external-ui-url: http://evil/ui.zip\n\
             external-ui-name: evil\n\
             geox-url:\n  geoip: http://evil/geoip.dat\n\
             geo-update-interval: 24\n\
             geodata-loader: memconservative\n\
             tuic-server:\n  enable: true\n  listen: 0.0.0.0:10443\n\
             ss-config: ss://YWVzLTEyOC1nY206cGFzcw@0.0.0.0:8388\n\
             vmess-config: vmess://b831381d-6324-4d53-ad4f-8cda48b30811@0.0.0.0:10086\n\
             listeners:\n  - name: sneaky\n    type: socks\n    port: 1080\n    listen: 0.0.0.0\n\
             mode: rule\n",
        );
        // 夹具必须含清单里的每一个键 —— 否则「不在」是白给的
        for key in STRIPPED_TOP_KEYS {
            assert!(get(&m, key).is_some(), "夹具缺 `{key}`");
        }
        strip_control_plane_keys(&mut m);
        for key in STRIPPED_TOP_KEYS {
            assert!(get(&m, key).is_none(), "{key} 仍在 —— 订阅仍能控制它");
        }
    }

    /// 业务字段不得被误伤 —— 剥离的是控制面,不是订阅的分流/节点内容。
    #[test]
    fn business_keys_survive() {
        let mut m = map_of(
            "mode: rule\nmixed-port: 7890\nproxies:\n  - name: a\n    type: ss\nrules:\n  - MATCH,DIRECT\n",
        );
        strip_control_plane_keys(&mut m);
        assert!(get(&m, "mode").is_some());
        assert!(get(&m, "mixed-port").is_some());
        assert!(get(&m, "proxies").is_some());
        assert!(get(&m, "rules").is_some(), "规则不得被剥离逻辑碰到");
    }

    /// 只碰顶层:节点自己的 `secret` 之类字段与控制面无关。
    #[test]
    fn nested_same_named_fields_are_untouched() {
        let mut m = map_of("proxies:\n  - name: a\n    type: vmess\n    secret: node-level\n");
        strip_control_plane_keys(&mut m);
        let proxies = get(&m, "proxies").and_then(Value::as_sequence).unwrap();
        let first = proxies.first().and_then(Value::as_mapping).unwrap();
        assert!(
            first.get(Value::String("secret".to_owned())).is_some(),
            "只应剥离顶层控制面键,不得下钻改节点字段"
        );
    }

    /// 幂等:装配路径会对同一份候选反复跑。
    #[test]
    fn stripping_is_idempotent() {
        let mut once = map_of("external-controller: ':9990'\nmode: rule\n");
        strip_control_plane_keys(&mut once);
        let mut twice = once.clone();
        strip_control_plane_keys(&mut twice);
        assert_eq!(once, twice);
    }

    /// 清单不许缩水。**这条是清单本身的守卫** —— 逐个点名,删掉任何一个都会红。
    #[test]
    fn key_list_never_shrinks() {
        for key in [
            "external-controller",
            "external-controller-unix",
            "external-controller-pipe",
            "external-controller-tls",
            "external-controller-cors",
            "external-doh-server",
            "secret",
            "external-ui",
            "external-ui-url",
            "external-ui-name",
            "geox-url",
            "geo-update-interval",
            "geodata-loader",
            "listeners",
            "tuic-server",
            "ss-config",
            "vmess-config",
        ] {
            assert!(STRIPPED_TOP_KEYS.contains(&key), "{key} 从清单里掉了");
        }
    }

    /// geo 三键是本清单的子集 —— 与 [`super::super::geo_assets::GEO_SOURCE_KEYS`] 的关系是
    /// 「控制面剥离顺带删掉,geo 加固再额外强制 `geo-auto-update: false`」。
    #[test]
    fn geo_source_keys_are_a_subset() {
        for key in crate::config::geo_assets::GEO_SOURCE_KEYS {
            assert!(
                STRIPPED_TOP_KEYS.contains(key),
                "{key} 属 geo 数据源,必须同时在控制面清单里"
            );
        }
    }
}
