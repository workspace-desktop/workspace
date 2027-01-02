//! Nothing of the old Settings gets lost: every row of its search index is in the search of this
//! app and on PAGES.md.

use serde_json::Value;
use workspace_settings_app::catalog::{GROUPS, PAGES};

#[test]
fn every_row_of_the_old_search_is_here() {
    let index = include_str!("../../../workspace-settings/search-index.json");
    let index: Value = serde_json::from_str(index).unwrap();
    let list = include_str!("../PAGES.md").to_lowercase();
    let mut missing = Vec::new();
    for old in index["pages"].as_array().unwrap() {
        let id = old["id"].as_str().unwrap();
        let Some(page) = PAGES.iter().find(|page| page.id == id) else {
            missing.push(format!("page {id}"));
            continue;
        };
        // (in sentence case here)
        let group = old["group"].as_str().unwrap();
        assert!(GROUPS[page.group].eq_ignore_ascii_case(group), "{id}");
        for row in old["rows"].as_array().unwrap() {
            let (row_id, title) = (row["id"].as_str().unwrap(), row["title"].as_str().unwrap());
            if !page.settings.iter().any(|it| it.row == row_id) {
                missing.push(format!("search: {id} {row_id}"));
            }
            if !list.contains(&title.to_lowercase()) {
                missing.push(format!("PAGES.md: {id}: {title}"));
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}
