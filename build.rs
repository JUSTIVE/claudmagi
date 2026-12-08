//! Hands the binary the commit it was built from (#276), so the settings
//! panel can say which build is running.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // Six digits of HEAD, and a `+` when the tree it was built from had
    // changes HEAD does not: a build made before its commit is not that
    // commit, and the panel should not say it is. No git at all (a source
    // tarball) is `unknown` rather than a failed build.
    let commit = match git(&["rev-parse", "--short=6", "HEAD"]) {
        Some(hash) if !hash.is_empty() => {
            let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
            format!("{}{}", &hash[..hash.len().min(6)], if dirty { "+" } else { "" })
        }
        _ => "unknown".to_string(),
    };
    println!("cargo:rustc-env=CLAUDMAGI_COMMIT={commit}");

    // Naming anything here turns off cargo's own "any file in the package"
    // rule, so what the binary is made of is named too. The git paths are
    // asked for rather than spelled out: in a worktree `.git` is a file.
    for path in ["build.rs", "src", "assets", "Cargo.toml", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let mut refs = vec!["HEAD".to_string(), "index".to_string(), "packed-refs".to_string()];
    refs.extend(git(&["symbolic-ref", "-q", "HEAD"]));
    for name in refs {
        if let Some(path) = git(&["rev-parse", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}
