//! Unlock-test data model.
//!
//! Ported from CVR's `media_unlock_checker`, with two project-specific changes:
//! 1. `region` carries the **raw uppercase country code** (alpha-2 preferred), not an
//!    emoji — the frontend renders the flag from the code via the vendored flag-icons set.
//! 2. items carry a `category` (AI / streaming / music / social) and a `logo_slug`
//!    (→ `assets/unlock-logos/<slug>.svg`) so the frontend can group into fieldsets and
//!    show the official logo. Both are filled by the registry in `mod.rs` after a checker
//!    returns, so individual checker ports stay verbatim (`checked` / `checked_region`).

use serde::{Deserialize, Serialize};

use super::util::get_local_date_string;

/// Category a service belongs to; drives the frontend's fieldset grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Ai,
    Streaming,
    Music,
    Social,
    /// 游戏平台(Steam 从「社交」移入)。
    Gaming,
    /// 加密货币与支付。
    Finance,
    /// 国内直连 —— 看国内站点是不是直连,而不是「解锁」。
    China,
    /// 香港本地台(前端默认隐藏)。
    HongKong,
}

/// One unlock-test result (or a `Pending` placeholder).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockItem {
    pub name: String,
    pub category: Category,
    /// Free-form status: `Yes` / `No` / `Failed` / `Pending` / service-specific
    /// (`Originals Only`, `Disallowed ISP`, …). The frontend maps it to colour + i18n.
    pub status: String,
    /// Raw uppercase country code (alpha-2 preferred), or `None`. The frontend renders the
    /// flag from this — the backend emits a bare code, never emoji (unlike CVR).
    pub region: Option<String>,
    /// Logo asset slug → `assets/unlock-logos/<slug>.svg` (dashboard-icons / simple-icons).
    pub logo_slug: String,
    pub check_time: Option<String>,
    /// 一句补充信息(国内直连的「省 市 运营商」/「DNS 服务器」)。没有就是 `None`。
    /// ⛔ 不放出口 IP —— 截图分享时会把用户的地址一起带出去。
    #[serde(default)]
    pub detail: Option<String>,
}

impl UnlockItem {
    /// Build a checked item. `category` / `logo_slug` are placeholders here and are
    /// overwritten by the registry in `mod.rs` (keyed on `name`) after the checker returns,
    /// so checker ports don't need to know their own category/slug.
    pub fn checked(name: &str, status: impl Into<String>, region: Option<String>) -> Self {
        Self {
            name: name.to_owned(),
            category: Category::Streaming,
            status: status.into(),
            region,
            logo_slug: String::new(),
            check_time: Some(get_local_date_string()),
            detail: None,
        }
    }

    /// 附一句补充信息(空串当没有)。
    #[must_use]
    pub fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail.filter(|d| !d.trim().is_empty());
        self
    }

    /// Checked item whose region is a country code.
    pub fn checked_region(name: &str, status: impl Into<String>, country_code: &str) -> Self {
        Self::checked(name, status, Some(Self::region_label(country_code)))
    }

    /// Normalize a country code for storage: trimmed + uppercased, no emoji (the frontend
    /// draws the flag). Kept as `region_label` so CVR checker ports call it unchanged.
    pub fn region_label(country_code: &str) -> String {
        country_code.trim().to_uppercase()
    }

    /// A not-yet-checked placeholder with its category + logo already assigned.
    pub fn pending(name: &str, category: Category, logo_slug: &str) -> Self {
        Self {
            name: name.to_owned(),
            category,
            status: "Pending".to_owned(),
            region: None,
            logo_slug: logo_slug.to_owned(),
            check_time: None,
            detail: None,
        }
    }
}
