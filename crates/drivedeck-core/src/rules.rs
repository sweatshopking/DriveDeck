//! The OneDrive client's way of matching names (skip_dir, skip_file), which DriveDeck's own sync program for
//! Nextcloud follows too.

/// Whether the client's skip_dir (`|`-separated wildcards, case ignored) leaves out the folder at
/// `rel`: the whole path first, then (unless strict matching is on) each part of it on its own.
pub fn skip_dir_matches(mask: &str, strict: bool, rel: &str) -> bool {
    let patterns: Vec<&str> = mask.split('|').collect();
    if mask.split('|').all(|p| p.trim().is_empty()) {
        return false;
    }
    let matches = |s: &str| patterns.iter().any(|p| wildcard(p, s));
    let bare = rel.trim_start_matches('/');
    let rooted = format!("/{bare}");
    for c in [bare, rooted.as_str()] {
        if matches(c) || matches(&format!("{c}/")) {
            return true;
        }
    }
    !strict && bare.split('/').filter(|s| !s.is_empty()).any(matches)
}

/// The client's wildcards: `*` any run of characters (`/` too), `?` one character, a space any one
/// whitespace character, everything else itself; case ignored; the whole text must match.
pub fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().flat_map(char::to_lowercase).collect();
    let t: Vec<char> = text.chars().flat_map(char::to_lowercase).collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        let one = |pc: char, tc: char| pc == '?' || pc == tc || (pc == ' ' && tc.is_whitespace());
        if pi < p.len() && p[pi] != '*' && one(p[pi], t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}
