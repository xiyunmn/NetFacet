//! Pure layout logic for the Applications table Name cell when multiple rule badges are active.
//!
//! Guarantees:
//! - App name always retains a guaranteed minimum readable width and never gets crushed off-screen
//!   by rule badges (`停采` / `代理` / `已排除` / `已隐藏`).
//! - Critical badges stay visible in priority order without shrinking font size; remaining badges
//!   collapse into a compact `+N` badge with full details shown on hover.
//! - Dynamically adapts to column resize, narrow windows, 125%/150% DPI, and `FontScale`.

use netfacet_protocol::RuleFlags;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBadgeKind {
    DisabledCapture,
    ProxyCore,
    ExcludedFromTotal,
    HiddenFromRanking,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppBadgeSpec {
    pub kind: AppBadgeKind,
    pub label: &'static str,
    pub detail: &'static str,
}

impl AppBadgeSpec {
    pub fn from_flags(flags: RuleFlags) -> Vec<Self> {
        let mut out = Vec::with_capacity(4);
        if flags.disable_app_capture {
            out.push(Self {
                kind: AppBadgeKind::DisabledCapture,
                label: "停采",
                detail: "已停止应用流量采集",
            });
        }
        if flags.is_proxy_core {
            out.push(Self {
                kind: AppBadgeKind::ProxyCore,
                label: "代理",
                detail: "标记为代理核心（独立分组不重复汇总）",
            });
        }
        if flags.exclude_from_app_total {
            out.push(Self {
                kind: AppBadgeKind::ExcludedFromTotal,
                label: "已排除",
                detail: "已从应用汇总排除",
            });
        }
        if flags.hide_from_ranking {
            out.push(Self {
                kind: AppBadgeKind::HiddenFromRanking,
                label: "已隐藏",
                detail: "已从默认排行隐藏",
            });
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppNameCellLayout {
    pub min_name_px: f32,
    pub visible_badges: Vec<AppBadgeSpec>,
    pub overflow_badges: Vec<AppBadgeSpec>,
}

impl AppNameCellLayout {
    /// Human-readable hover tooltip text for the collapsed `+N` badge.
    pub fn overflow_tooltip(&self) -> Option<String> {
        if self.overflow_badges.is_empty() {
            return None;
        }
        let lines: Vec<String> = self
            .overflow_badges
            .iter()
            .map(|b| format!("{}：{}", b.label, b.detail))
            .collect();
        Some(lines.join("\n"))
    }

    /// Full hover tooltip for the app name cell (full name + all active rule badges if any).
    pub fn name_tooltip(&self, full_name: &str, exe_path: Option<&str>) -> String {
        let mut parts = vec![full_name.to_string()];
        let all_labels: Vec<&'static str> = self
            .visible_badges
            .iter()
            .chain(self.overflow_badges.iter())
            .map(|b| b.label)
            .collect();
        if !all_labels.is_empty() {
            parts.push(format!("标签：{}", all_labels.join(" · ")));
        }
        if let Some(path) = exe_path.filter(|p| !p.trim().is_empty()) {
            parts.push(path.to_string());
        }
        parts.join("\n")
    }
}

/// Conservative pixel width estimate for a 13px-base badge pill at `font_scale`,
/// ensuring zero horizontal overflow across Segoe UI / Microsoft YaHei UI at 100–150% DPI.
fn estimate_badge_width_px(label: &str, font_scale: f32) -> f32 {
    let scale = font_scale.clamp(0.85, 1.5);
    let text_w: f32 = label
        .chars()
        .map(|c| {
            if c.is_ascii() {
                8.2 * scale
            } else {
                14.0 * scale
            }
        })
        .sum();
    // 6px left + 6px right padding + 2px border/safety margin
    text_w + 14.0
}

/// The name column must always fit its icon, a readable name and the collapsed tag entry.
/// Shared by initial/persisted widths and the table's resize constraint.
pub fn minimum_app_name_column_width(font_scale: f32) -> f32 {
    let scale = font_scale.clamp(0.85, 1.5);
    (64.0 + 104.0 * scale + estimate_badge_width_px("+4", scale)).ceil()
}

/// Computes which rule badges remain inline and which collapse into `+N` for a given column width
/// and user `font_scale` (1.0 for Standard, 0.92 for Small, 1.10 for Large).
pub fn compute_app_name_cell_layout(
    flags: RuleFlags,
    col_width_px: f32,
    font_scale: f32,
) -> AppNameCellLayout {
    let scale = font_scale.clamp(0.85, 1.5);
    let badges = AppBadgeSpec::from_flags(flags);

    // Table cell horizontal padding (~16px) + 20px icon + 8px icon gap.
    const FIXED_OVERHEAD_PX: f32 = 46.0;
    const NAME_BADGES_GAP_PX: f32 = 8.0;
    const BADGE_GAP_PX: f32 = 4.0;

    let usable = (col_width_px - FIXED_OVERHEAD_PX).max(0.0);
    if badges.is_empty() {
        return AppNameCellLayout {
            min_name_px: usable.min(104.0 * scale),
            visible_badges: Vec::new(),
            overflow_badges: Vec::new(),
        };
    }

    // Reserve a guaranteed readable width for the app name (at least ~104px at 100% scale when the
    // column allows it, and always >= 54% of usable width in very narrow columns).
    let preferred_min_name = 104.0 * scale;
    let min_name_px = if usable <= preferred_min_name {
        (usable * 0.56).min(usable)
    } else {
        preferred_min_name.max(usable * 0.42).min(usable)
    };

    let badge_budget = (usable - min_name_px - NAME_BADGES_GAP_PX).max(0.0);

    // Check if every badge fits comfortably with zero collapsing.
    let total_all_w: f32 = badges
        .iter()
        .enumerate()
        .map(|(i, b)| {
            estimate_badge_width_px(b.label, scale) + if i > 0 { BADGE_GAP_PX } else { 0.0 }
        })
        .sum();

    if total_all_w <= badge_budget {
        return AppNameCellLayout {
            min_name_px,
            visible_badges: badges,
            overflow_badges: Vec::new(),
        };
    }

    // Otherwise collapse trailing lower-priority badges into `+N`, reserving room for the `+N` pill.
    let overflow_pill_w = estimate_badge_width_px("+4", scale);
    let mut visible = Vec::new();
    let mut used = 0.0_f32;

    for (ix, badge) in badges.iter().enumerate() {
        let bw = estimate_badge_width_px(badge.label, scale);
        let next_used = used + if visible.is_empty() { 0.0 } else { BADGE_GAP_PX } + bw;
        let remaining_after = badges.len() - (ix + 1);
        let needed_with_overflow = if remaining_after > 0 {
            next_used + BADGE_GAP_PX + overflow_pill_w
        } else {
            next_used
        };
        if needed_with_overflow <= badge_budget {
            visible.push(*badge);
            used = next_used;
        } else {
            break;
        }
    }

    let overflow_badges = badges[visible.len()..].to_vec();
    AppNameCellLayout {
        min_name_px,
        visible_badges: visible,
        overflow_badges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_four_flags() -> RuleFlags {
        RuleFlags {
            hide_from_ranking: true,
            exclude_from_app_total: true,
            is_proxy_core: true,
            disable_app_capture: true,
        }
    }

    #[test]
    fn default_column_keeps_name_budget_and_collapses_excess_badges() {
        let layout = compute_app_name_cell_layout(all_four_flags(), 260.0, 1.0);
        assert!(layout.min_name_px >= 100.0);
        assert_eq!(layout.visible_badges.len(), 1);
        assert_eq!(layout.visible_badges[0].kind, AppBadgeKind::DisabledCapture);
        assert_eq!(layout.overflow_badges.len(), 3);
        let tip = layout.overflow_tooltip().unwrap();
        assert!(tip.contains("代理"));
        assert!(tip.contains("已排除"));
        assert!(tip.contains("已隐藏"));
    }

    #[test]
    fn wide_column_reveals_all_badges_without_overflow() {
        let layout = compute_app_name_cell_layout(all_four_flags(), 460.0, 1.0);
        assert_eq!(layout.visible_badges.len(), 4);
        assert!(layout.overflow_badges.is_empty());
        assert!(layout.overflow_tooltip().is_none());
    }

    #[test]
    fn narrow_column_and_large_font_scale_never_crush_name() {
        let flags = RuleFlags {
            is_proxy_core: true,
            exclude_from_app_total: true,
            ..Default::default()
        };
        // At 220px with Large font scale (1.1x), badges collapse so name remains legible.
        let layout = compute_app_name_cell_layout(flags, 220.0, 1.1);
        assert!(layout.min_name_px >= 90.0);
        assert!(layout.visible_badges.len() + layout.overflow_badges.len() == 2);
        assert!(!layout.overflow_badges.is_empty());

        // Extreme narrow column collapses all badges into +N while preserving >= 50% usable width for name.
        let tiny = compute_app_name_cell_layout(flags, 150.0, 1.0);
        assert!(tiny.min_name_px >= 58.0);
        assert!(tiny.visible_badges.is_empty());
        assert_eq!(tiny.overflow_badges.len(), 2);
    }

    #[test]
    fn priority_order_keeps_critical_badges_first() {
        let flags = RuleFlags {
            hide_from_ranking: true,
            exclude_from_app_total: true,
            is_proxy_core: true,
            disable_app_capture: false,
        };
        let layout = compute_app_name_cell_layout(flags, 276.0, 1.0);
        assert_eq!(layout.visible_badges[0].kind, AppBadgeKind::ProxyCore);
        assert!(!layout.overflow_badges.is_empty());
    }

    #[test]
    fn minimum_column_fits_readable_name_and_overflow_for_all_font_scales() {
        for scale in [0.92, 1.0, 1.1, 1.5] {
            let width = minimum_app_name_column_width(scale);
            let layout = compute_app_name_cell_layout(all_four_flags(), width, scale);
            assert!(layout.min_name_px >= 104.0 * scale);
            assert_eq!(layout.overflow_badges.len(), 4);
            assert!(46.0 + layout.min_name_px + 8.0 + estimate_badge_width_px("+4", scale) <= width);
        }
    }
}
