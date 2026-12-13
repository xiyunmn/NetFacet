//! Row selection distinguishes processes by PID and start time.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RowKey {
    App(i64),
    Process {
        app_id: i64,
        pid: u32,
        start_time_utc: i64,
    },
    Device(String),
}

impl RowKey {
    pub fn app_id(&self) -> Option<i64> {
        match *self {
            RowKey::App(id) | RowKey::Process { app_id: id, .. } => Some(id),
            RowKey::Device(_) => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TableSelection {
    selected: HashSet<RowKey>,
    anchor: Option<RowKey>,
}

impl TableSelection {
    pub fn is_selected(&self, key: &RowKey) -> bool {
        self.selected.contains(key)
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &RowKey> {
        self.selected.iter()
    }

    pub fn anchor(&self) -> Option<&RowKey> {
        self.anchor.as_ref()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn select_all(&mut self, ordered_visible: &[RowKey]) {
        self.selected.clear();
        for k in ordered_visible {
            self.selected.insert(k.clone());
        }
        self.anchor = ordered_visible.first().cloned();
    }

    /// Click selection strictly matching `ordered_visible` (the currently sorted visual row order).
    pub fn click(&mut self, key: RowKey, ctrl: bool, shift: bool, ordered_visible: &[RowKey]) {
        if shift {
            if let Some(anchor) = &self.anchor {
                let i1 = ordered_visible.iter().position(|k| k == anchor);
                let i2 = ordered_visible.iter().position(|k| k == &key);
                if let (Some(a), Some(b)) = (i1, i2) {
                    if !ctrl {
                        self.selected.clear();
                    }
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    for item in &ordered_visible[lo..=hi] {
                        self.selected.insert(item.clone());
                    }
                    return;
                }
            }
        }

        if ctrl {
            if !self.selected.remove(&key) {
                self.selected.insert(key.clone());
            }
            self.anchor = Some(key);
        } else {
            self.selected.clear();
            self.selected.insert(key.clone());
            self.anchor = Some(key);
        }
    }

    /// Right-click preserves an existing multi-selection when right-clicking an already-selected row.
    pub fn ensure_context_target(&mut self, key: RowKey) {
        if !self.selected.contains(&key) {
            self.selected.clear();
            self.selected.insert(key.clone());
            self.anchor = Some(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui05_shift_selection_follows_sorted_visual_order() {
        let rows = vec![RowKey::App(30), RowKey::App(10), RowKey::App(20), RowKey::App(40)];
        let mut sel = TableSelection::default();
        sel.click(RowKey::App(10), false, false, &rows);
        sel.click(RowKey::App(40), false, true, &rows);
        assert_eq!(sel.len(), 3);
        assert!(sel.is_selected(&RowKey::App(10)));
        assert!(sel.is_selected(&RowKey::App(20)));
        assert!(sel.is_selected(&RowKey::App(40)));
        assert!(!sel.is_selected(&RowKey::App(30)));
    }

    #[test]
    fn ui06_process_rows_for_same_app_select_independently() {
        let p1 = RowKey::Process { app_id: 1, pid: 100, start_time_utc: 10 };
        let p2 = RowKey::Process { app_id: 1, pid: 200, start_time_utc: 11 };
        let rows = vec![p1.clone(), p2.clone()];
        let mut sel = TableSelection::default();
        sel.click(p1.clone(), false, false, &rows);
        assert!(sel.is_selected(&p1));
        assert!(!sel.is_selected(&p2));
    }
}
