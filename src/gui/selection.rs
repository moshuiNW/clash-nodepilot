//! A single selection plan drives counts, previews, file output and temporary subscriptions.
use super::*;
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    All,
    Good,
    Skipped,
    Failed,
    Pending,
    Cancelled,
}
impl Tab {
    fn category(r: &NodeResult) -> Self {
        if r.is_usable() {
            Self::Good
        } else if r.is_failed() {
            Self::Failed
        } else {
            match r.status.as_str() {
                "skipped" => Self::Skipped,
                "aborted" => Self::Cancelled,
                _ => Self::Pending,
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Stats {
    pub(super) counts: [usize; 6],
    pub(super) ip_count: usize,
    pub(super) peak: f64,
    pub(super) mean: f64,
}
impl Stats {
    pub(super) fn new(rows: &[NodeResult]) -> Self {
        let mut stats = Self::default();
        stats.counts[0] = rows.len();
        for row in rows {
            stats.ip_count += usize::from(row.ip_info.is_some());
            let tab = Tab::category(row);
            stats.counts[tab as usize] += 1;
            if tab == Tab::Good {
                let speed = row.download_bps.unwrap_or_default();
                stats.mean += speed;
                stats.peak = stats.peak.max(speed);
            }
        }
        stats.mean /= stats.counts[Tab::Good as usize].max(1) as f64;
        stats
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    Name,
    Download,
    Upload,
    Latency,
    Jitter,
    Loss,
}

fn compare<T: PartialOrd>(a: Option<T>, b: Option<T>, desc: bool) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let ord = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

pub(super) struct View {
    pub(super) query: String,
    pub(super) tab: Tab,
    pub(super) sort: Sort,
    pub(super) descending: bool,
    pub(super) only_selected: bool,
    pub(super) selected: HashSet<usize>,
    pub(super) compiled: Result<CompiledFilters, String>,
    pub(super) visible: Vec<usize>,
    pub(super) eligible: Vec<bool>,
    pub(super) filtered: Vec<usize>,
    pub(super) hidden: usize,
    pub(super) dirty: bool,
    include_skipped: bool,
}
impl View {
    pub(super) fn new(p: &UiPrefs) -> Self {
        Self {
            query: String::new(),
            tab: Tab::All,
            sort: Sort::Download,
            descending: true,
            only_selected: false,
            selected: HashSet::new(),
            compiled: p.compile(),
            visible: vec![],
            eligible: vec![],
            filtered: vec![],
            hidden: 0,
            dirty: true,
            include_skipped: p.include_skipped,
        }
    }
    pub(super) fn recompile(&mut self, p: &UiPrefs) {
        self.dirty = true;
        self.include_skipped = p.include_skipped;
        self.compiled = p.compile();
    }
    pub(super) fn exclusion(&self, r: &NodeResult) -> Option<&'static str> {
        if !r.is_usable() {
            if r.status != "skipped" || r.latency.is_none() {
                return Some("尚无有效下载结果");
            }
            if !self.include_skipped {
                return Some("仅测延迟，可在导出条件中允许");
            }
        }
        match &self.compiled {
            Ok(f) => f.exclusion(r),
            Err(_) => Some("导出条件有误"),
        }
    }
    pub(super) fn select_visible(&mut self) {
        self.selected.extend(self.visible.iter().copied());
        self.only_selected = true;
        self.sync_selection();
    }
    pub(super) fn clear_selection(&mut self) {
        self.selected.clear();
        self.only_selected = false;
        self.sync_selection();
    }
    pub(super) fn refresh(&mut self, rows: &[NodeResult]) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let query = self.query.trim().to_lowercase();
        self.visible.clear();
        self.eligible.clear();
        self.eligible.resize(rows.len(), false);
        for (i, r) in rows.iter().enumerate() {
            if self.tab != Tab::All && Tab::category(r) != self.tab {
                continue;
            }
            if !query.is_empty()
                && !r.name.to_lowercase().contains(&query)
                && !r.proxy_type.to_lowercase().contains(&query)
            {
                continue;
            }
            self.visible.push(i);
            self.eligible[i] = self.exclusion(r).is_none();
        }
        let desc = self.descending;
        self.visible.sort_unstable_by(|&a, &b| {
            let (x, y) = (&rows[a], &rows[b]);
            let ord = match self.sort {
                Sort::Name => compare(Some(&x.name), Some(&y.name), desc),
                Sort::Download => compare(x.download_bps, y.download_bps, desc),
                Sort::Upload => compare(x.upload_bps, y.upload_bps, desc),
                Sort::Latency => compare(x.latency, y.latency, desc),
                Sort::Jitter => compare(x.jitter, y.jitter, desc),
                Sort::Loss => compare(x.packet_loss, y.packet_loss, desc),
            };
            ord.then_with(|| x.name.cmp(&y.name))
        });
        self.sync_selection();
    }
    pub(super) fn sync_selection(&mut self) {
        self.hidden = self
            .selected
            .iter()
            .filter(|&&i| !self.eligible.get(i).copied().unwrap_or(false))
            .count();
        self.filtered.clear();
        self.filtered.extend(
            self.visible.iter().copied().filter(|&i| {
                self.eligible[i] && (!self.only_selected || self.selected.contains(&i))
            }),
        );
    }
    pub(super) fn toggle_sort(&mut self, key: Sort) {
        self.descending = if self.sort == key {
            !self.descending
        } else {
            matches!(key, Sort::Download | Sort::Upload)
        };
        self.sort = key;
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(name: &str, status: &str, mbs: f64) -> NodeResult {
        let proxy = ProxyEntry {
            name: name.into(),
            server: String::new(),
            proxy_type: "http".into(),
            origin: String::new(),
            port: 80,
            raw: Default::default(),
        };
        let mut n = NodeResult::pending(&proxy, 80);
        n.latency = Some(42);
        n.status = status.into();
        n.download_bps = (mbs > 0.).then_some(mbs * 1048576.);
        n
    }
    #[test]
    fn selection_cannot_bypass_search_or_export_filters() {
        let rows = vec![
            fixture("香港一", "done", 9.),
            fixture("香港二", "done", 17.),
            fixture("日本", "done", 23.),
            fixture("香港三", "skipped", 0.),
        ];
        let mut view = View::new(&UiPrefs {
            min_download_filter: "10".into(),
            ..Default::default()
        });
        view.query = "香港".into();
        view.only_selected = true;
        view.selected.extend(0..4);
        view.refresh(&rows);
        assert_eq!(view.filtered, [1]);
        assert_eq!(view.hidden, 3);
        view.recompile(&UiPrefs {
            exclude_regex: "[".into(),
            ..Default::default()
        });
        view.refresh(&rows);
        assert!(view.filtered.is_empty());
    }
    #[test]
    fn high_latency_rows_remain_selectable_and_explicit_limits_still_apply() {
        let mut rows = vec![
            fixture("HK", "done", 7.97),
            fixture("JP", "done", 5.69),
            fixture("SG", "skipped", 0.),
        ];
        rows[0].latency = Some(872);
        rows[1].latency = Some(929);
        let mut view = View::new(&UiPrefs::default());
        view.refresh(&rows);
        view.select_visible();
        assert_eq!(view.selected.len(), 3);
        assert_eq!(view.filtered, [0, 1]);
        view.recompile(&UiPrefs {
            max_latency_filter: "800".into(),
            ..Default::default()
        });
        view.refresh(&rows);
        assert_eq!(view.hidden, 3);
        assert!(view.filtered.is_empty());
        assert_eq!(view.exclusion(&rows[0]), Some("延迟超出导出上限"));
        view.recompile(&UiPrefs::default());
        view.refresh(&rows);
        assert_eq!(view.filtered, [0, 1]);
        view.clear_selection();
        assert!(!view.only_selected && view.selected.is_empty());
        assert_eq!(view.filtered, [0, 1]);
    }

    #[test]
    fn pending_cancelled_and_skipped_are_not_failed() {
        let rows = ["pending", "skipped", "aborted", "error"].map(|k| fixture("x", k, 0.));
        assert_eq!(Stats::new(&rows).counts, [4, 0, 1, 1, 1, 1]);
    }
}
