//! What the search and the start page know about the pages, and how the search ranks it.

pub use crate::pages::{GROUPS, PAGES};

/// One of the categories of the start page.
pub struct Group {
    pub name: &'static str,
    /// What people can do there, in one line.
    pub about: &'static str,
    /// A Phosphor icon.
    pub icon: &'static str,
    /// A drawn icon, as PNG. See `icons/gen.py`.
    pub picture: &'static [u8],
}

pub struct Page {
    /// As the old Settings calls it.
    pub id: &'static str,
    pub title: &'static str,
    /// What is there, in one line.
    pub about: &'static str,
    /// Which of [`GROUPS`].
    pub group: usize,
    /// A Phosphor icon.
    pub icon: &'static str,
    pub words: &'static [&'static str],
    pub settings: &'static [Setting],
}

pub struct Setting {
    /// The id of the row in the old Settings, empty if it has none.
    pub row: &'static str,
    pub title: &'static str,
    pub words: &'static [&'static str],
}

pub const fn s(row: &'static str, title: &'static str, words: &'static [&'static str]) -> Setting {
    Setting { row, title, words }
}

pub fn page(id: &str) -> Option<usize> {
    PAGES.iter().position(|it| it.id == id)
}

/// 0 to 3 for a title that fits, the best is 0. 4 when every word is somewhere in the title or in
/// `words`. The same as in the old Settings.
fn rank(title: &str, words: &[&str], query: &str) -> Option<u8> {
    let title = title.to_lowercase();
    if title == query {
        Some(0)
    } else if title.starts_with(query) {
        Some(1)
    } else if title.contains(&format!(" {query}")) {
        Some(2)
    } else if title.contains(query) {
        Some(3)
    } else {
        let all = format!("{title} {}", words.join(" ").to_lowercase());
        query
            .split_whitespace()
            .all(|word| all.contains(word))
            .then_some(4)
    }
}

/// What fits the typed text.
#[derive(Default)]
pub struct Matches {
    /// Pages whose name or keywords fit, the best first.
    pub pages: Vec<usize>,
    /// (page, setting), the best first.
    pub settings: Vec<(usize, usize)>,
    /// Which pages have anything that fits. The others fade on the start page. (F7)
    pub marked: Vec<bool>,
    /// Whether the best fit is a setting rather than a page.
    pub setting_first: bool,
}

pub fn find(query: &str) -> Matches {
    let query = query.trim().to_lowercase();
    let mut found = Matches {
        marked: vec![false; PAGES.len()],
        ..Matches::default()
    };
    if query.is_empty() {
        return found;
    }
    let mut pages = Vec::new();
    let mut settings = Vec::new();
    for (p, page) in PAGES.iter().enumerate() {
        let group = GROUPS[page.group].name;
        let words: Vec<&str> = page.words.iter().copied().chain([group]).collect();
        if let Some(at) = rank(page.title, &words, &query) {
            pages.push((at, p));
        }
        for (n, setting) in page.settings.iter().enumerate() {
            if let Some(at) = rank(setting.title, setting.words, &query) {
                settings.push((at, p, n));
            }
        }
    }
    // (the sort keeps the order of the start page among equals)
    pages.sort_by_key(|(at, ..)| *at);
    settings.sort_by_key(|(at, ..)| *at);
    // A page goes before a setting, unless only the setting has exactly this name and the page has
    // the word further back: "memory" is the setting, not the page "Voice memory".
    found.setting_first = match (pages.first(), settings.first()) {
        (Some((page, _)), Some((setting, ..))) => *setting < *page && *page > 1,
        (None, Some(_)) => true,
        _ => false,
    };
    for &(_, p) in &pages {
        found.marked[p] = true;
    }
    for &(_, p, _) in &settings {
        found.marked[p] = true;
    }
    found.pages = pages.into_iter().map(|(_, p)| p).collect();
    found.settings = settings.into_iter().map(|(_, p, n)| (p, n)).collect();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(query: &str) -> (Vec<&'static str>, Vec<&'static str>) {
        let found = find(query);
        let pages = found.pages.iter().map(|&p| PAGES[p].title).collect();
        let settings = (found.settings.iter())
            .map(|&(p, s)| PAGES[p].settings[s].title)
            .collect();
        (pages, settings)
    }

    #[test]
    fn finds_single_settings() {
        let (_, settings) = names("bar thick");
        assert_eq!(settings.first(), Some(&"Bar thickness"));
        let (_, settings) = names("dark mode");
        assert!(settings.contains(&"Light or dark"));
        assert_eq!(names("zzzz"), (vec![], vec![]));
    }

    #[test]
    fn a_page_goes_first_when_its_name_fits() {
        assert!(!find("displ").setting_first);
        assert!(find("memory").setting_first);
    }

    #[test]
    fn ids_are_unique() {
        for (n, one) in PAGES.iter().enumerate() {
            assert_eq!(page(one.id), Some(n));
            assert!(one.group < GROUPS.len());
        }
    }
}
