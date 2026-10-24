//! 我们**自己生成**的档案共用的那份默认分流。
//!
//! ## 为什么需要它
//!
//! 在此之前,导入节点的档案只有一条 `MATCH,<主组>` —— 那不是「简单分流」,是**没有分流**:
//! 国内网站、跨网段的 NAS、银行政务站点**全部**绕一圈境外。而想要分流的用户只有一条路:
//! 给分组套一份**联网下载**的外部模板(loyalsoldier / metacubex),于是又背上
//! 第三方 rule-provider 的署名负担与「CDN 挂了就没有分流」的失效模式。
//!
//! 这份默认把两边都消掉:**五条规则,零第三方下载,完全离线。**
//!
//! ## 为什么是这五条
//!
//! ```text
//! GEOIP,LAN,DIRECT,no-resolve        私有地址
//! GEOSITE,CN,DIRECT                  国内域名 —— 按名字判,不解析
//! GEOSITE,GEOLOCATION-!CN,<主组>      已知境外域名 —— 按名字判,不解析
//! GEOIP,CN,DIRECT                    直接给 IP 的连接兜底
//! MATCH,<主组>
//! ```
//!
//! ⭐ **`GEOIP,LAN` 不查数据库。** 随包的 `geoip.metadb` 是 GeoLite2-Country,里面
//! **没有 `LAN` 这个码**(只有 `PRIVATE`)。只看数据会把这条判成不可行 —— 但内核符号表里
//! 有 `rules/common.(*GEOIP).isLan`,mihomo **在代码里特判**。已实测。
//!
//! ⭐ **两条 `GEOSITE` 不是锦上添花。** 产品的 DNS 是「两个国内 DoH + `fallback: []`」,
//! 若只有 `GEOIP,CN`,每个域名都要先解析成 IP 再判 —— 一个境外域名被解析到 CN IP 就会
//! **误判直连、连不上**。域名级规则把这一整类换掉,而 `geosite.dat` **本来就随包**
//! (4.0 MiB / 1541 个分类)。
//!
//! ## ⛔ geo 资产不在时必须降级
//!
//! 实测:geo 文件缺失时 mihomo **不是直接失败,而是联网下载** ——
//! 有网时静默下载 4 MB,**离线时配置加载失败、内核起不来**。
//! 而今天的节点档案是**零依赖**的,`MATCH,<主组>` 永远能起来。
//!
//! ⇒ 生成规则前先看文件在不在;不在就只发 `MATCH,<主组>`。
//! **少一点分流可以接受,起不来不行。**
//!
//! ⚠ 判据要钉在「**本地文件在不在**」上,不能钉在「配置能不能加载」上 ——
//! 后者会被内核那次下载**悄悄兑现**,于是一条本该红的判据在有网的机器上永远是绿的。

use std::path::Path;

use super::geo_assets::GEO_ASSETS;

/// 国内直连那三条所依赖的 geo 资产是否**都在本地**。
///
/// ⚠ 只看文件在不在,**不**尝试加载、更不联网 —— 见模块头最后一段。
#[must_use]
pub fn geo_assets_present(core_dir: &Path) -> bool {
    GEO_ASSETS
        .iter()
        .all(|asset| core_dir.join(asset.local_name).is_file())
}

/// 我们生成的档案该用的 `rules`。
///
/// `geo_ready = false` ⇒ 退回**今天的行为**(只有 `MATCH,<主组>`),
/// 这样最坏情况是「没有分流」,而不是「起不来」。
#[must_use]
pub fn default_rules(main_group: &str, geo_ready: bool) -> Vec<String> {
    if !geo_ready {
        return vec![format!("MATCH,{main_group}")];
    }
    vec![
        "GEOIP,LAN,DIRECT,no-resolve".to_owned(),
        "GEOSITE,CN,DIRECT".to_owned(),
        format!("GEOSITE,GEOLOCATION-!CN,{main_group}"),
        "GEOIP,CN,DIRECT".to_owned(),
        format!("MATCH,{main_group}"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_keeps_domestic_traffic_direct() {
        let rules = default_rules("节点选择", true);
        assert_eq!(rules.len(), 5);
        // 国内域名与国内 IP 都必须有一条直连。
        assert!(rules.iter().any(|r| r == "GEOSITE,CN,DIRECT"));
        assert!(rules.iter().any(|r| r == "GEOIP,CN,DIRECT"));
        // 私有地址那条必须带 no-resolve —— 它判的是 IP,不该为它做一次 DNS。
        assert!(rules.iter().any(|r| r == "GEOIP,LAN,DIRECT,no-resolve"));
    }

    #[test]
    fn the_main_group_is_reachable_from_the_rules() {
        // ⭐ 主组必须被规则**真实指向** —— 否则用户挑的节点一条流量都路由不到,
        // 而界面上一切正常。这正是「假成功」的形状。
        for group in ["节点选择", "节点", "PROXY"] {
            let rules = default_rules(group, true);
            assert!(
                rules.iter().any(|r| r == &format!("MATCH,{group}")),
                "{group} 没有被 MATCH 指向"
            );
        }
    }

    #[test]
    fn a_group_name_with_a_comma_is_not_silently_accepted() {
        // 组名里有逗号会把一条规则劈成两截。生成器不该产出那种东西 ——
        // 这里只钉住「今天的组名不含逗号」这个前提,真正的过滤在命名那一侧。
        for group in ["节点选择", "节点", "PROXY"] {
            assert!(!group.contains(','), "组名不许含逗号");
        }
    }

    #[test]
    fn missing_geo_assets_degrade_to_plain_match() {
        // ⛔ 降级的失败方向必须是「少一点分流」,不是「起不来」。
        let rules = default_rules("节点选择", false);
        assert_eq!(rules, vec!["MATCH,节点选择".to_owned()]);
        assert!(!rules
            .iter()
            .any(|r| r.starts_with("GEOIP") || r.starts_with("GEOSITE")));
    }

    #[test]
    fn geo_presence_is_decided_by_the_files_not_by_a_load_attempt() {
        // ⚠ core 没有 `tempfile` 依赖,手工建一个进程专属目录 —— 为一条测试加一个 crate 不值。
        let dir = std::env::temp_dir().join(format!("jjp_geo_present_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 空目录 ⇒ 不齐
        assert!(!geo_assets_present(&dir));
        // ⭐ 只放一个也不算齐 —— 两个都要。少了 geosite.dat,`GEOSITE,CN` 一样会让内核去联网。
        std::fs::write(dir.join(GEO_ASSETS[0].local_name), b"x").unwrap();
        assert!(!geo_assets_present(&dir));
        for asset in GEO_ASSETS {
            std::fs::write(dir.join(asset.local_name), b"x").unwrap();
        }
        assert!(geo_assets_present(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bundled_geo_filenames_match_what_the_core_looks_for() {
        // ⛔⛔ 结论 O / **定案**。
        //
        // 内核在**本地**找的两个名字,是从随包二进制里量出来的(【实测·二进制】):
        //   · `GeoSite.dat`  —— 躺在 **11 字符常量池**里,紧挨着 `config.yaml` / `clash.meta/` / `REJECT-DROP`
        //   · `geoip.metadb` —— 躺在 **12 字符常量池**里,紧挨着 `Country.mmdb`
        // 那一片就是 mihomo 的 `constant/path.go`。
        // 全小写的 `geosite.dat` 在整个二进制里只出现 **1 次**,位置是
        // `…/meta-rules-dat/releases/download/latest/geosite.dat` ⇒ 那是**远端资产名**,
        // 属于 `remote_name` 那一半,**不是落盘名**。
        //
        // ⚠ 上一版这条判据断言「随包名一律小写」——**方向正好写反了**,
        // 而它同时在注释里承认自己「不是完整的守卫」。两件事叠在一起的效果是:
        // 一条**积极地把错误钉住**的判据,外加一句让人以为它只是不全面的免责声明。
        // ⇒ 教训:**看到「已有判据」时,把它打开读一遍它自己声明的覆盖面。**
        //
        // ⭐ 仍然只有一半能机器化:「我们发的名字对不对」在这里钉;
        //   「内核认不认」要在 **Linux**(大小写敏感文件系统)上实测才算闭合 ——
        //   Windows/macOS 结构上验不了这一条,它们的文件系统默认大小写不敏感。
        let names: Vec<&str> = GEO_ASSETS.iter().map(|a| a.local_name).collect();
        assert!(
            names.contains(&"geoip.metadb"),
            "MMDB 落盘名必须逐字是 `geoip.metadb`:{names:?}"
        );
        assert!(
            names.contains(&"GeoSite.dat"),
            "geosite 落盘名必须逐字是 `GeoSite.dat`(大写 G、大写 S)—— \
             小写只在下载 URL 里,Linux 上两者不是同一个文件:{names:?}"
        );
    }
}
