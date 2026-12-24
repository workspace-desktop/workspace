//! The shared fixture cases in `desktop/workspace-search/tests/fixtures`, which the JS
//! copies run too (`node desktop/workspace-search/tests/*.test.js`).

use super::calc::{evaluate, format_number};
use super::rates::{parse_cache, Rates};
use super::units::{convert, format_conversion, format_source, Units};

fn fixture(name: &str) -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../workspace-search/tests/fixtures")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn sep(c: &serde_json::Value) -> char {
    c["dec"].as_str().unwrap().chars().next().unwrap()
}

#[test]
fn calc_cases() {
    let doc = fixture("calc-cases.json");
    let mut failed = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let input = c["input"].as_str().unwrap();
        let dec = sep(c);
        let got = evaluate(input, dec).map(|v| format_number(v, dec));
        let want = c["result"].as_str().map(str::to_string);
        if got != want {
            failed.push(format!("{input:?} ({dec}): got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn units_cases() {
    let doc = fixture("units-cases.json");
    let rates = Rates {
        date: doc["rates"]["date"].as_str().unwrap().into(),
        rates: doc["rates"]["rates"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_f64().unwrap()))
            .collect(),
    };
    let units = Units::builtin();
    let mut failed = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let input = c["input"].as_str().unwrap();
        let dec = sep(c);
        let r = if c["currency"].as_bool().unwrap() {
            Some(&rates)
        } else {
            None
        };
        let got = convert(input, units, dec, r).map(|x| {
            format!(
                "{} = {}",
                format_source(&x, dec),
                format_conversion(&x, dec)
            )
        });
        let want = c["result"].as_str().map(str::to_string);
        if got != want {
            failed.push(format!("{input:?} ({dec}): got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn rates_cache_cases() {
    let doc = fixture("rates-cases.json");
    for c in doc["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let got = parse_cache(c["text"].as_str().unwrap());
        match c["date"].as_str() {
            None => assert!(got.is_none(), "{name}: should be refused"),
            Some(date) => {
                let got = got.unwrap_or_else(|| panic!("{name}: should parse"));
                assert_eq!(got.date, date, "{name}");
                assert_eq!(
                    got.rates.len() as u64,
                    c["count"].as_u64().unwrap(),
                    "{name}"
                );
                assert_eq!(got.rates.get("USD").copied(), c["USD"].as_f64(), "{name}");
            }
        }
    }
}

#[test]
fn provider_cases() {
    use super::{actions_from_json, search_all, settings_from_json, Kind, Providers, Sources};
    use crate::appmatch::{rank, Query, RawFields, SearchFields};
    let doc = fixture("providers-cases.json");
    let apps: Vec<(String, SearchFields)> = doc["apps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let name = a["name"].as_str().unwrap().to_string();
            let kw: Vec<&str> = a["keywords"]
                .as_array()
                .unwrap()
                .iter()
                .map(|k| k.as_str().unwrap())
                .collect();
            let f = SearchFields::new(&RawFields {
                name: vec![&name],
                keywords: kw,
                id: a["id"].as_str().unwrap(),
                ..Default::default()
            });
            (name, f)
        })
        .collect();
    let settings = settings_from_json(
        include_str!("../../../workspace-settings/search-index.json"),
        |_| false,
    );
    let actions_doc = include_str!("../../../workspace-search/data/actions.json");
    let kind = |k: Kind| match k {
        Kind::Calculator => "calculator",
        Kind::Apps => "apps",
        Kind::Settings => "settings",
        Kind::Actions => "actions",
    };
    let mut failed = Vec::new();
    for c in doc["cases"].as_array().unwrap() {
        let query = c["query"].as_str().unwrap();
        let actions = actions_from_json(actions_doc, c["surface"] == "overview");
        let ranked = rank(apps.iter(), |a| &a.1, &Query::parse(query), 5);
        let app_refs: Vec<(&str, &SearchFields)> =
            ranked.iter().map(|a| (a.0.as_str(), &a.1)).collect();
        let src = Sources {
            providers: Providers {
                labs: [true; 5],
                ..Providers::default()
            },
            dec: '.',
            rates: None,
            settings: &settings,
            actions: &actions,
        };
        let groups = search_all(query, &app_refs, &src, |_| None);
        let got: Vec<serde_json::Value> = groups
            .iter()
            .map(|g| {
                serde_json::json!({
                    "kind": kind(g.kind),
                    "titles": g.items.iter().map(|i| i.title.clone()).collect::<Vec<_>>(),
                    "subtitles": g.items.iter().map(|i| i.subtitle.clone()).collect::<Vec<_>>(),
                })
            })
            .collect();
        if serde_json::Value::Array(got.clone()) != c["groups"] {
            failed.push(format!(
                "{} {query:?}: got {}",
                c["surface"],
                serde_json::Value::Array(got)
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn providers_follow_config() {
    use super::Providers;
    let doc: serde_json::Value =
        serde_json::json!({ "search": { "currency": true, "actions": false, "settings": "yes" } });
    let p = Providers::from_config(Some(&doc));
    assert!(p.currency && !p.actions && p.settings && p.calculator);
    assert_eq!(Providers::from_config(None), Providers::default());
    assert!(!Providers::default().currency);
}

/// The same cases as desktop/workspace-settings/tests/labs.test.js.
#[test]
fn labs_pages_show_only_while_on() {
    use super::{builtin_settings, settings_results, Lab, Providers, Query};
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../workspace-settings/tests/labs-cases.json"
    ))
    .unwrap();
    for c in cases.as_array().unwrap() {
        let on: Vec<&str> = Lab::ALL
            .iter()
            .filter(|(lab, _)| lab.on(&c["doc"]))
            .map(|(_, name)| *name)
            .collect();
        assert_eq!(serde_json::json!(on), c["on"], "{}", c["doc"]);
    }
    let found = |p: Providers, text: &str| -> Vec<String> {
        let q = Query::parse(text);
        settings_results(builtin_settings(), &q, text.len(), |e| {
            e.lab.is_none_or(|l| p.labs[l as usize])
        })
        .into_iter()
        .map(|i| match i.target {
            super::Target::Settings { page, .. } => page,
            _ => unreachable!(),
        })
        .collect()
    };
    let off = found(Providers::from_config(None), "ai workspaces");
    assert!(off.contains(&"labs".to_string()) && !off.contains(&"agent-workspaces".to_string()));
    let doc = serde_json::json!({ "labs": { "agentWorkspaces": true } });
    let on = found(Providers::from_config(Some(&doc)), "ai workspaces");
    assert!(on.contains(&"agent-workspaces".to_string()), "{on:?}");
}

#[test]
fn keystroke_budget() {
    use super::{builtin_actions, builtin_settings, search_all, Providers, Sources};
    let src = Sources {
        providers: Providers::default(),
        dec: '.',
        rates: None,
        settings: builtin_settings(),
        actions: builtin_actions(),
    };
    let typed = [
        "bar position",
        "night light",
        "100 km in mi",
        "terminal",
        "12*7+3",
    ];
    let start = std::time::Instant::now();
    let mut keys = 0;
    for q in typed {
        for i in 1..=q.len() {
            let _ = search_all(&q[..i], &[], &src, |_| None);
            keys += 1;
        }
    }
    let per_key = start.elapsed().as_secs_f64() * 1000.0 / keys as f64;
    // A debug build on a loaded test machine; release is several times faster.
    assert!(per_key < 2.0, "{per_key:.3} ms per keystroke");
}
