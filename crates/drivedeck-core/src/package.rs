// SPDX-FileCopyrightText: © 2026 sweatshopking
// SPDX-License-Identifier: GPL-3.0-or-later

//! Installing a downloaded package with the system's package manager, as root.

use std::path::Path;

/// As root: a copy nobody else can change, which is what's checked and installed. (The file that was
/// downloaded could be exchanged while the password is being typed. Also for a link to something only
/// root may read: nobody can read the copy before it's known to be the package.)
const INSTALL: &str = r#"set -e
d=$(mktemp -d /var/tmp/drivedeck.XXXXXXXXXX)
trap 'rm -rf "$d"' EXIT
f="$d/$(basename "$1")"
(umask 077; cat "$1" > "$f")
echo "$2  $f" | sha256sum -c --status
chmod 755 "$d"
chmod 644 "$f"
shift 2
"$@" "$f""#;

/// `install`: "pkexec", then the package manager and what it's told; the package goes last. `sum`:
/// the SHA-256 it must have.
pub fn as_root(install: &[&str], package: &Path, sum: &str) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    all.extend(install.first().map(|s| s.to_string()));
    all.extend(["/bin/sh", "-c", INSTALL, "sh"].map(String::from));
    all.push(package.to_string_lossy().into_owned());
    all.push(sum.to_string());
    all.extend(install.iter().skip(1).map(|s| s.to_string()));
    all
}

// (it's a shell script)
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn only_the_very_package_is_installed() {
        let dir = std::env::temp_dir().join(format!("dd-package-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (package, out) = (dir.join("a b.deb"), dir.join("out"));
        std::fs::write(&package, "hello\n").unwrap();
        let sum = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03";
        // ("env" stands for pkexec, and a script for the package manager: it notes what it got)
        let note = format!("cp \"$1\" '{}'; echo \"$1\"; exit 5", out.display());
        let run = || {
            let all = as_root(&["env", "sh", "-c", &note, "x"], &package, sum);
            Command::new(&all[0]).args(&all[1..]).output().unwrap()
        };
        let done = run();
        assert_eq!(done.status.code(), Some(5), "how it went is passed on");
        assert_eq!(std::fs::read(&out).unwrap(), b"hello\n");
        let at = String::from_utf8(done.stdout).unwrap();
        assert!(at.starts_with("/var/tmp/drivedeck.") && at.ends_with("/a b.deb\n"));
        assert!(!Path::new(at.trim()).exists(), "nothing is left");
        std::fs::remove_file(&out).unwrap();
        std::fs::write(&package, "HELLO\n").unwrap();
        assert!(!run().status.success() && !out.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
