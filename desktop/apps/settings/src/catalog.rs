//! What the search and the start page know about the pages, and how the search ranks it.

pub use crate::pages::{GROUPS, PAGES};

/// One of the categories of the start page.
pub struct Group {
    pub name: &'static str,
    /// What people can do there, in one line.
    pub about: &'static str,
    /// A Phosphor icon.
    pub icon: &'static str,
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

/// Whether every typed word is the start of one of these words. "lock" is no start of "block".
fn has_all<'a>(query: &str, texts: impl IntoIterator<Item = &'a str> + Clone) -> bool {
    let parts = |text: &'a str| text.split(|c: char| !c.is_alphanumeric());
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|typed| !typed.is_empty())
        .all(|typed| {
            let mut words = texts.clone().into_iter().flat_map(parts);
            words.any(|word| word.to_lowercase().starts_with(typed))
        })
}

/// How well a name and its other words fit what was typed, the best is 0.
fn rank<'a>(title: &'a str, words: &[&'a str], query: &'a str) -> Option<u8> {
    let name = title.to_lowercase();
    if name == query {
        Some(0)
    } else if name.starts_with(query) {
        Some(1)
    } else if name.contains(&format!(" {query}")) {
        Some(2)
    } else if has_all(query, [title]) {
        Some(3)
    } else {
        has_all(query, [title].into_iter().chain(words.iter().copied())).then_some(4)
    }
}

/// What fits the typed text.
#[derive(Default)]
pub struct Matches {
    /// Pages whose name or keywords fit, the best first.
    pub pages: Vec<usize>,
    /// (page, setting), the best first.
    pub settings: Vec<(usize, usize)>,
    /// Whether the best fit is a setting rather than a page.
    pub setting_first: bool,
}

pub fn find(query: &str) -> Matches {
    let query = query.trim().to_lowercase();
    let mut found = Matches::default();
    if !query.chars().any(char::is_alphanumeric) {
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
                // (words of a setting that are just what was typed are what people call it, such
                // as "lock screen" for "Screen lock")
                let is_called = setting.words.iter().any(|it| it.to_lowercase() == query);
                settings.push((if is_called { at.min(1) } else { at }, p, n));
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
    fn lock_screen_finds_the_lock_and_nothing_that_blocks() {
        let (_, settings) = names("lock screen");
        assert_eq!(
            settings,
            [
                "Screen lock",
                "Automatic screen lock",
                "Lock after",
                "Show on lock screen",
                "When the screen locks or goes blank",
            ]
        );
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
