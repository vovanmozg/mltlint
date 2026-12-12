//! Puts the git branch and commit into `--version`, so builds from different
//! branches can be told apart. Without git (e.g. a source archive) both are
//! left out.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let o = Command::new("git").args(args).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let s = String::from_utf8(o.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn main() {
    let commit = git(&["rev-parse", "--short=7", "HEAD"]);
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD");
    let info = match (branch, commit) {
        (Some(b), Some(c)) => format!("{b} {c}"),
        (None, Some(c)) => c,
        _ => String::new(),
    };
    println!("cargo:rustc-env=MLTLINT_BUILD={info}");
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
            println!("cargo:rerun-if-changed={dir}/{r}");
        }
    }
}
