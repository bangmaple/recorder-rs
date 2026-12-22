//! Window picker without a toolkit. Enumeration runs on a worker; titles live only in the open picker (never stored or
//! logged).

use crate::capture::windows::{self as cw, WinRow, WindowSource};

#[derive(Default)]
pub struct WindowPicker {
    pub open: bool,
    pub query: String,
    /// All rows of the open picker, and the indices shown under the current query.
    all: Vec<WinRow>,
    shown: Vec<usize>,
    /// A worker is listing windows: a second `open` does nothing.
    pub loading: bool,
}

impl WindowPicker {
    /// False: a listing is already under way.
    pub fn begin_load(&mut self) -> bool {
        !std::mem::replace(&mut self.loading, true)
    }

    /// The listing landed: the picker opens with an empty query.
    pub fn loaded(&mut self, rows: Vec<WinRow>) {
        self.loading = false;
        self.all = rows;
        self.search("");
        self.open = true;
    }

    pub fn search(&mut self, q: &str) {
        self.query = q.into();
        self.shown = cw::filter(&self.all, q);
    }

    pub fn rows(&self) -> impl Iterator<Item = &WinRow> {
        self.shown.iter().map(|&i| &self.all[i])
    }

    /// The shown row `i`; a minimised one cannot be chosen. Choosing closes the picker.
    pub fn choose(&mut self, i: i32) -> Option<WinRow> {
        let row = self.shown.get(i.max(0) as usize).map(|&k| self.all[k].clone()).filter(|r| !r.minimized)?;
        self.close();
        Some(row)
    }

    /// Forgets every title.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.all = Vec::new();
        self.shown = Vec::new();
    }
}

/// The window the user chose this session `(hwnd, pid, exe)`, only while it lives, is not minimised and is still the
/// same process and exe. None (open the picker) otherwise: never another window of the same app (it could be a private
/// one). A reused handle is caught by the pid and exe check.
pub fn still_there(src: &dyn WindowSource, chosen: &(u64, u32, String), exe: &str) -> Option<u64> {
    let (h, pid, e) = chosen;
    if !e.eq_ignore_ascii_case(exe) {
        return None;
    }
    cw::pickable(src.list(), None).iter().any(|r| r.hwnd == *h && r.pid == *pid && !r.minimized && r.exe.eq_ignore_ascii_case(exe)).then_some(*h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cw::RawWin;

    struct Fake(Vec<RawWin>);
    impl WindowSource for Fake {
        fn list(&self) -> Vec<RawWin> {
            self.0.clone()
        }
    }

    fn w(hwnd: u64, title: &str, exe: &str, minimized: bool) -> RawWin {
        RawWin { hwnd, pid: 9, title: title.into(), exe: exe.into(), visible: true, cloaked: false, tool: false, minimized, w: 800, h: 600, own: false }
    }

    #[test]
    fn minimised_row_cannot_be_chosen() {
        let mut p = WindowPicker::default();
        assert!(p.begin_load() && !p.begin_load(), "one listing at a time");
        p.loaded(cw::pickable(vec![w(5, "Min", "m.exe", true)], None));
        assert!(p.choose(0).is_none() && p.open);
        p.close();
        assert!(!p.open && p.rows().next().is_none());
    }

    #[test]
    fn current_is_only_the_exact_chosen_window() {
        let chosen = (5, 9, "a.exe".to_string());
        let at = |wins: Vec<RawWin>, exe: &str| still_there(&Fake(wins), &chosen, exe);
        assert_eq!(at(vec![w(5, "A", "a.exe", false), w(6, "Private", "a.exe", false)], "a.exe"), Some(5), "valid choice: that exact hwnd");
        assert_eq!(at(vec![w(5, "A", "a.exe", false)], "other.exe"), None);
        assert_eq!(at(vec![w(6, "Private", "a.exe", false)], "a.exe"), None, "chosen window closed: no other window of the app");
        assert_eq!(at(vec![RawWin { pid: 77, ..w(5, "Other", "a.exe", false) }], "a.exe"), None, "handle reused by another process");
        assert_eq!(at(vec![w(5, "A", "a.exe", true)], "a.exe"), None, "minimised");
    }
}
