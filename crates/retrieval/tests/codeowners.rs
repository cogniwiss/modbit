//! Who a CODEOWNERS file assigns a path to (PX-224).

use modbit_retrieval::codeowners::{CodeOwners, CodeOwnersState};

fn owners(file: &str, path: &str) -> Option<Vec<String>> {
    let a = CodeOwners::parse("CODEOWNERS", file.as_bytes())
        .unwrap()
        .of(path);
    assert_eq!(a.state, CodeOwnersState::Read);
    a.rule.is_some().then_some(a.assigned)
}

#[test]
fn the_last_line_that_matches_decides_also_when_it_names_nobody() {
    let f = "# all\n* @all\n/src/ @src b@example.com @src # why\n/src/gen/\n*.md @docs\n";
    let is = |p: &str, o: &[&str]| {
        assert_eq!(
            owners(f, p),
            Some(o.iter().map(|s| (*s).to_owned()).collect()),
            "{p}"
        );
    };
    is("a.txt", &["@all"]);
    is("src/x/y.rs", &["@src", "b@example.com"]);
    is("src/gen/y.rs", &[]);
    is("src/gen/y.md", &["@docs"]);
    assert_eq!(owners("/src/ @src\n", "lib/a.rs"), None, "no line matches");
}

#[test]
fn a_pattern_matches_what_the_documented_rules_say() {
    for (pattern, yes, no) in [
        ("*", &["a", "a/b/c"][..], &[][..]),
        ("*.js", &["a.js", "x/y/a.js"], &["a.jsx", "js"]),
        (
            "/build/logs/",
            &["build/logs/a", "build/logs/x/a"],
            &["x/build/logs/a", "build/logs"],
        ),
        ("docs/*", &["docs/a.md"], &["docs/x/a.md", "x/docs/a.md"]),
        ("apps/", &["apps/a", "x/apps/y/a"], &["apps", "myapps/a"]),
        ("/docs/", &["docs/a"], &["x/docs/a"]),
        ("/docs", &["docs", "docs/x/a"], &["docs2/a", "x/docs/a"]),
        ("docs/api", &["docs/api/a", "docs/api"], &["x/docs/api"]),
        ("**/logs", &["logs/a", "x/y/logs/a"], &["x/logs2/a"]),
        (
            "a/**/z",
            &["a/z", "a/b/c/z", "a/b/z/q"],
            &["a/b/zz", "b/a/z"],
        ),
        ("/a/**", &["a/b", "a/b/c"], &["a", "b/a/c"]),
        ("/a/*/c.rs", &["a/b/c.rs"], &["a/b/b/c.rs", "a/c.rs"]),
        ("/a/*/", &["a/b/c"], &["a/b"]),
        ("x?.rs", &["x1.rs", "q/x2.rs"], &["x.rs", "x12.rs"]),
        ("a\\ b/c.txt", &["a b/c.txt"], &["a/c.txt"]),
        ("/Src/", &["Src/a"], &["src/a"]),
        ("/\u{e9}/", &["\u{e9}/a"], &["e/a"]),
    ] {
        let f = format!("{pattern} @o\n");
        for p in yes {
            assert!(owners(&f, p).is_some(), "`{pattern}` covers {p}");
        }
        for p in no {
            assert!(owners(&f, p).is_none(), "`{pattern}` does not cover {p}");
        }
    }
}

#[test]
fn a_line_that_is_not_understood_is_reported_and_makes_an_earlier_answer_uncertain() {
    let f = "/src/ @src\r\n!/src/a @x\r\n[Section] @x\r\n/a[0-9] @x\r\n\\#a @x\r\n/src/ nobody\r\n/a//b @x\r\n/ @x\r\n../a @x\r\n/src/ @a/b/c\r\n/lib/ @lib\r\n";
    let parsed = CodeOwners::parse("CODEOWNERS", f.as_bytes()).unwrap();
    let a = parsed.of("src/a");
    let lines: Vec<u32> = a.unsupported.iter().map(|u| u.line).collect();
    assert_eq!(lines, [2, 3, 4, 5, 6, 7, 8, 9, 10], "{a:?}");
    assert!(a.unsupported.iter().all(|u| !u.reason.is_empty()));
    assert_eq!(a.assigned, ["@src"]);
    assert!(a.rule.unwrap().uncertain, "a later line may decide");
    let lib = parsed.of("lib/a").rule.unwrap();
    assert_eq!((lib.line, lib.uncertain), (11, false));
}

#[test]
fn an_answer_is_bounded_and_a_file_that_cannot_be_read_as_one_is_refused() {
    let many = "!x @a\n".repeat(500);
    let a = CodeOwners::parse("CODEOWNERS", many.as_bytes())
        .unwrap()
        .of("x");
    assert_eq!((a.unsupported.len(), a.unsupported_lines), (20, 500));
    assert!(CodeOwners::parse("CODEOWNERS", &[0xff, 0xfe, 0x41]).is_err());
    let big = vec![b'#'; 3 * 1024 * 1024 + 1];
    assert!(CodeOwners::parse("CODEOWNERS", &big).is_err());
    // Many wildcards against a long name: no exponential search.
    let f = format!("{}b @o\n", "a*".repeat(60));
    assert_eq!(owners(&f, &"a".repeat(4000)), None);
}
