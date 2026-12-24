use super::*;

#[test]
fn it_takes_what_the_app_says() {
    let of = |s: &str| args(&s.split(' ').map(String::from).collect::<Vec<_>>());
    let a = of("--sync --resync --resync-auth --confdir /x --dry-run --verbose").unwrap();
    assert!(a.resync && a.dry && !a.monitor && !a.force && a.confdir == Path::new("/x"));
    assert!(of("--monitor --confdir=/y z").is_err() && of("--monitor").is_err());
}
