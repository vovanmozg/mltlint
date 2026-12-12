//! Checks docs/REQUIREMENTS.md against the tests: every requirement must list
//! at least one test, and every listed test must exist as a `#[test]`
//! function in the named file. Top-level headings without a dot (SCAN, CLI,
//! ...) are groups, not requirements.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

struct Req {
    id: String,
    refs: Vec<String>,
}

fn parse(doc: &str) -> Vec<Req> {
    let mut reqs: Vec<Req> = Vec::new();
    for line in doc.lines() {
        if let Some(id) = line.strip_prefix("## ") {
            reqs.push(Req { id: id.trim().to_string(), refs: Vec::new() });
        } else if let Some(r) = reqs.last_mut() {
            // A reference is a whole line of the form path:name.
            let l = line.trim();
            if !l.is_empty() && !l.contains(' ') && l.contains(':') {
                r.refs.push(l.to_string());
            }
        }
    }
    reqs
}

/// Whether `src` has a `#[test]` function called `name`. Other attributes,
/// comments and doc comments may sit between the two.
fn has_test(src: &str, name: &str) -> bool {
    let lines: Vec<&str> = src.lines().map(str::trim).collect();
    let decl = format!("fn {name}(");
    lines.iter().enumerate().any(|(i, l)| {
        l.starts_with(&decl)
            && lines[..i]
                .iter()
                .rev()
                .take_while(|p| p.starts_with("#[") || p.starts_with("//"))
                .any(|p| *p == "#[test]")
    })
}

#[test]
fn requirements_map_to_tests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let doc = fs::read_to_string(root.join("docs/REQUIREMENTS.md")).unwrap();
    let reqs = parse(&doc);
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    let (mut checked, mut covered, mut refs) = (0, 0, 0);
    for r in &reqs {
        if !ids.insert(r.id.as_str()) {
            errors.push(format!("{}: duplicate requirement id", r.id));
        }
        if !r.id.contains('.') {
            if !r.refs.is_empty() {
                errors.push(format!("{}: group heading should not list tests", r.id));
            }
            continue;
        }
        checked += 1;
        if r.refs.is_empty() {
            errors.push(format!("{}: no test", r.id));
            continue;
        }
        let mut ok = true;
        for rf in &r.refs {
            refs += 1;
            let Some((file, name)) = rf.rsplit_once(':') else { unreachable!() };
            match fs::read_to_string(root.join(file)) {
                Err(_) => {
                    errors.push(format!("{}: {rf}: no such file", r.id));
                    ok = false;
                }
                Ok(src) if !has_test(&src, name) => {
                    errors.push(format!("{}: {rf}: no #[test] fn {name} in {file}", r.id));
                    ok = false;
                }
                Ok(_) => {}
            }
        }
        if ok {
            covered += 1;
        }
    }
    eprintln!("requirements: {checked}, covered: {covered}, test references: {refs}");
    assert!(checked > 0, "no requirements found");
    assert!(errors.is_empty(), "REQUIREMENTS.md is out of sync with the tests:\n{}", errors.join("\n"));
}

#[test]
fn checker_catches_problems() {
    let doc = "## A\n\ntext\n\n## A.B\n\ntext\n\n## A.C\n\ntext\nsrc/x.rs:t\n";
    let reqs = parse(doc);
    assert_eq!(reqs.iter().map(|r| r.refs.len()).collect::<Vec<_>>(), [0, 0, 1]);
    let src = "#[test]\n// note\nfn real() {}\nfn helper() {}\n#[test]\n#[ignore]\nfn skipped() {}\n";
    assert!(has_test(src, "real"));
    assert!(has_test(src, "skipped"));
    assert!(!has_test(src, "helper"));
    assert!(!has_test(src, "missing"));
}
