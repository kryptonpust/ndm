//! Choosing files of a torrent: a long list made short by search and folders, with a mark
//! for the files to download first. Used by the add dialog and for torrents in the list.

use ndm_types::media::by_path;

use crate::{Strings, format};

/// One file to choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickFile {
    /// Position in the torrent.
    pub index: u32,
    /// Path inside the torrent, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// The checkbox.
    pub selected: bool,
    /// Downloaded before the others.
    pub first: bool,
    /// Already downloaded: it cannot be unticked.
    pub there: bool,
}

/// A folder's checkbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// No file is ticked.
    None,
    /// Some are.
    Some,
    /// All are.
    All,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickRow {
    /// A folder; its checkbox and mark act on the files shown below it.
    Folder {
        /// Its path.
        path: String,
        /// The files below it that are shown.
        check: Check,
        /// All of them come first.
        first: bool,
        /// "12 files · 4.1 GB".
        summary: String,
    },
    /// A file.
    File {
        /// Position in the torrent.
        index: u32,
        /// Name without its folder.
        name: String,
        /// "1.2 GB".
        size: String,
        /// The checkbox.
        selected: bool,
        /// The mark.
        first: bool,
        /// Already downloaded.
        there: bool,
        /// Below a folder line.
        indent: bool,
    },
}

/// The files and what is shown of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picker {
    /// By folder, then name, numbers in numeric order.
    files: Vec<PickFile>,
    query: String,
    /// The last file clicked and what it became: where a Shift-click starts.
    anchor: Option<(u32, bool)>,
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

impl Picker {
    /// A list of `files`, in any order.
    pub fn new(mut files: Vec<PickFile>) -> Self {
        files.sort_by(|a, b| by_path(&a.path, &b.path).then(a.index.cmp(&b.index)));
        Self {
            files,
            query: String::new(),
            anchor: None,
        }
    }

    /// All files.
    pub fn files(&self) -> &[PickFile] {
        &self.files
    }

    /// Show only files whose path has every word of `q`.
    pub fn set_query(&mut self, q: &str) {
        q.trim().clone_into(&mut self.query);
        self.anchor = None;
    }

    /// Is the list narrowed by a search?
    pub fn is_searching(&self) -> bool {
        !self.query.is_empty()
    }

    fn shown(&self) -> Vec<usize> {
        let words: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        (0..self.files.len())
            .filter(|&i| {
                words.is_empty() || {
                    let path = self.files[i].path.to_lowercase();
                    words.iter().all(|w| path.contains(w))
                }
            })
            .collect()
    }

    /// The lines to draw.
    pub fn rows(&self, s: &Strings) -> Vec<PickRow> {
        let shown = self.shown();
        let folders = self.files.iter().any(|f| f.path.contains('/'));
        let mut out = Vec::with_capacity(shown.len() + 8);
        for group in
            shown.chunk_by(|&a, &b| split(&self.files[a].path).0 == split(&self.files[b].path).0)
        {
            let files = || group.iter().map(|&i| &self.files[i]);
            let folder = split(&self.files[group[0]].path).0;
            let below = folders && !folder.is_empty();
            if below {
                let on = files().filter(|f| f.selected).count();
                out.push(PickRow::Folder {
                    path: folder.to_owned(),
                    check: match on {
                        0 => Check::None,
                        n if n == group.len() => Check::All,
                        _ => Check::Some,
                    },
                    first: files().all(|f| f.first || f.there) && files().any(|f| f.first),
                    summary: s.f(
                        "pick-folder-summary",
                        &[
                            ("n", group.len().into()),
                            ("size", format::size(files().map(|f| f.size).sum()).into()),
                        ],
                    ),
                });
            }
            out.extend(files().map(|f| PickRow::File {
                index: f.index,
                name: split(&f.path).1.to_owned(),
                size: format::size(f.size),
                selected: f.selected,
                first: f.first,
                there: f.there,
                indent: below,
            }));
        }
        out
    }

    fn set(&mut self, i: usize, on: bool) {
        let f = &mut self.files[i];
        f.selected = on || f.there;
        f.first &= f.selected && !f.there;
    }

    /// A click on file `index`. With Shift, everything shown from the last clicked file to
    /// this one becomes what that one became.
    pub fn click(&mut self, index: u32, shift: bool) {
        let shown = self.shown();
        let at = |x: u32| shown.iter().position(|&i| self.files[i].index == x);
        let Some(here) = at(index) else { return };
        let from = self.anchor.filter(|_| shift);
        if let Some((start, on)) = from.and_then(|(a, on)| Some((at(a)?, on))) {
            for &i in &shown[start.min(here)..=start.max(here)] {
                self.set(i, on);
            }
            return;
        }
        let on = !self.files[shown[here]].selected;
        self.set(shown[here], on);
        self.anchor = Some((index, on));
    }

    fn below(&self, folder: &str) -> Vec<usize> {
        let mut v = self.shown();
        v.retain(|&i| split(&self.files[i].path).0 == folder);
        v
    }

    /// Tick all shown files of a folder, or untick them when all are ticked.
    pub fn click_folder(&mut self, folder: &str) {
        let v = self.below(folder);
        let on = v.iter().any(|&i| !self.files[i].selected);
        for i in v {
            self.set(i, on);
        }
        self.anchor = None;
    }

    /// Tick or untick every file that is shown; the others stay as they are.
    pub fn set_shown(&mut self, on: bool) {
        for i in self.shown() {
            self.set(i, on);
        }
        self.anchor = None;
    }

    fn set_first(&mut self, which: &[usize]) {
        let open = |f: &PickFile| !f.there;
        let on = which
            .iter()
            .any(|&i| open(&self.files[i]) && !self.files[i].first);
        for &i in which {
            let f = &mut self.files[i];
            if open(f) {
                f.first = on;
                // Asking for a file first is asking for it.
                f.selected |= on;
            }
        }
    }

    /// Flip the "first" mark of a file.
    pub fn click_first(&mut self, index: u32) {
        let v = self.files.iter().position(|f| f.index == index);
        self.set_first(v.as_slice());
    }

    /// Mark all shown files of a folder, or take the marks away when all have one.
    pub fn click_folder_first(&mut self, folder: &str) {
        self.set_first(&self.below(folder));
    }

    /// "12 of 340 files · 4.1 GB", and how many come first.
    pub fn summary(&self, s: &Strings) -> String {
        let sel = || self.files.iter().filter(|f| f.selected);
        let mut text = s.f(
            "add-torrent-summary",
            &[
                ("selected", sel().count().into()),
                ("total", self.files.len().into()),
                ("size", format::size(sel().map(|f| f.size).sum()).into()),
            ],
        );
        let first = self.first().len();
        if first > 0 {
            text.push_str(" · ");
            text.push_str(&s.f("pick-first-count", &[("n", first.into())]));
        }
        text
    }

    /// Is every file ticked?
    pub fn all_selected(&self) -> bool {
        self.files.iter().all(|f| f.selected)
    }

    fn indices(&self, keep: impl Fn(&PickFile) -> bool) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .files
            .iter()
            .filter(|f| keep(f))
            .map(|f| f.index)
            .collect();
        v.sort_unstable();
        v
    }

    /// The ticked files.
    pub fn selection(&self) -> Vec<u32> {
        self.indices(|f| f.selected)
    }

    /// The ticked files that come first.
    pub fn first(&self) -> Vec<u32> {
        self.indices(|f| f.selected && f.first)
    }

    /// The ticked files that are not there yet.
    pub fn missing(&self) -> Vec<u32> {
        self.indices(|f| f.selected && !f.there)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(paths: &[&str]) -> Picker {
        Picker::new(
            (0..)
                .zip(paths)
                .map(|(index, p)| PickFile {
                    index,
                    path: (*p).to_owned(),
                    size: 1_000_000,
                    selected: true,
                    first: false,
                    there: false,
                })
                .collect(),
        )
    }

    fn show() -> Picker {
        picker(&[
            "S1/e10.mkv",
            "S1/e2.mkv",
            "S1/e1.mkv",
            "S1/e2.srt",
            "S2/e1.mkv",
            "readme.txt",
        ])
    }

    fn lines(p: &Picker) -> Vec<String> {
        p.rows(&Strings::en_us())
            .into_iter()
            .map(|r| match r {
                PickRow::Folder { path, check, .. } => format!("{path}/ {check:?}"),
                PickRow::File {
                    name,
                    selected,
                    first,
                    ..
                } => format!(
                    "{}{}{name}",
                    if selected { "+" } else { "-" },
                    if first { "!" } else { "" }
                ),
            })
            .collect()
    }

    #[test]
    fn folders_and_numbers_are_in_order() {
        assert_eq!(
            lines(&show()),
            [
                "+readme.txt",
                "S1/ All",
                "+e1.mkv",
                "+e2.mkv",
                "+e2.srt",
                "+e10.mkv",
                "S2/ All",
                "+e1.mkv"
            ]
        );
    }

    #[test]
    fn a_search_limits_what_select_all_touches() {
        let mut p = show();
        p.set_shown(false);
        p.set_query("s1 .MKV");
        assert_eq!(lines(&p), ["S1/ None", "-e1.mkv", "-e2.mkv", "-e10.mkv"]);
        p.set_shown(true);
        p.set_query("");
        assert_eq!(
            p.selection(),
            [0, 1, 2],
            "neither the subtitle nor season 2"
        );
        p.set_query("nothing like it");
        assert!(lines(&p).is_empty());
    }

    #[test]
    fn shift_click_does_a_range_of_what_is_shown() {
        let mut p = show();
        p.click(2, false); // e1 off
        p.click(0, true); // through e10
        assert_eq!(p.selection(), [4, 5]);
        p.set_query("mkv");
        p.click(1, false); // e2 on
        p.click(4, true); // over e10 to season 2, but not the hidden subtitle
        assert_eq!(p.selection(), [0, 1, 4, 5]);
    }

    #[test]
    fn folders_act_as_one() {
        let mut p = show();
        p.click(1, false);
        assert!(lines(&p).contains(&"S1/ Some".into()));
        p.click_folder("S1");
        assert!(lines(&p).contains(&"S1/ All".into()));
        p.click_folder("S1");
        assert_eq!(p.selection(), [4, 5]);
    }

    #[test]
    fn first_implies_ticked_and_unticking_forgets_it() {
        let mut p = show();
        p.set_shown(false);
        p.click_first(4);
        assert_eq!((p.selection(), p.first()), (vec![4], vec![4]));
        p.click(4, false);
        assert!(p.first().is_empty());
        p.click_folder_first("S1");
        assert_eq!(p.first(), [0, 1, 2, 3]);
        assert!(
            p.summary(&Strings::en_us()).ends_with("4 first"),
            "{}",
            p.summary(&Strings::en_us())
        );
        p.click_folder_first("S1");
        assert!(p.first().is_empty());
        assert_eq!(p.selection().len(), 4, "still wanted");
    }

    #[test]
    fn what_is_there_stays() {
        let mut p = show();
        p.files[0].there = true;
        let i = p.files[0].index;
        p.set_shown(false);
        assert_eq!(p.selection(), [i]);
        p.click(i, false);
        p.click_first(i);
        assert_eq!((p.selection(), p.first()), (vec![i], vec![]));
        assert!(p.missing().is_empty());
        p.click(4, false);
        assert_eq!(p.missing(), [4]);
    }
}
