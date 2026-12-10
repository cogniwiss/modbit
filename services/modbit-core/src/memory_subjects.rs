//! The subjects of a knowledge record (REQ-PX-223): the file or definition
//! a memory item is about, bound by the digest of its content.
//!
//! The Core computes every digest itself from the task's workspace — the
//! model or a person names a path and, optionally, a definition, never a
//! digest — through the workspace's path policy (normalization, symlink
//! resolution, protected patterns), and the content never leaves this
//! module: only its sha256 does. Binding reads a file; it is not a
//! retrieval, writes no retrieval record and satisfies no
//! retrieval-before-edit check.
//!
//! An item holds while each of its subjects still has its digest. Where the
//! repository's revision is does not matter: a commit that does not touch a
//! subject leaves the item offered, and an edit to a subject — committed or
//! not — takes it out.

use std::collections::BTreeMap;
use std::path::Path;

use modbit_memory::{MemoryItem, Subject};
use modbit_workspace::{PathPolicy, content_hash};

/// The most subjects one item may be bound to.
pub const MAX_SUBJECTS: usize = 8;

/// The largest file a subject may be in.
const MAX_SUBJECT_FILE_BYTES: u64 = 4 * 1024 * 1024;

type Refusal = (String, String);

fn refuse(code: &str, detail: impl Into<String>) -> Refusal {
    (code.to_owned(), detail.into())
}

/// The root-relative path and the bytes of a subject's file, through the
/// path policy of `root`.
fn read(policy: &PathPolicy, path: &str) -> Result<(String, Vec<u8>), Refusal> {
    let resolved = policy
        .check(path)
        .map_err(|e| refuse("SUBJECT_REFUSED", format!("{path}: {e}")))?;
    let meta = std::fs::metadata(&resolved.absolute)
        .map_err(|_| refuse("SUBJECT_NOT_FOUND", format!("{path}: no such file")))?;
    if !meta.is_file() {
        return Err(refuse(
            "SUBJECT_NOT_FOUND",
            format!("{path}: not a regular file"),
        ));
    }
    if meta.len() > MAX_SUBJECT_FILE_BYTES {
        return Err(refuse(
            "SUBJECT_REFUSED",
            format!("{path}: larger than {MAX_SUBJECT_FILE_BYTES} bytes"),
        ));
    }
    let bytes = std::fs::read(&resolved.absolute)
        .map_err(|e| refuse("SUBJECT_NOT_FOUND", format!("{path}: {e}")))?;
    Ok((resolved.relative, bytes))
}

/// The digest of one definition of a file: sha256 of the bytes of its whole
/// span. `symbol` is a name, or `Container::name` / `Container.name` for a
/// member. A name that more than one definition of the file has is refused
/// with the qualified names it could mean.
fn symbol_digest(path: &str, bytes: &[u8], symbol: &str) -> Result<String, Refusal> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        refuse(
            "SUBJECT_NOT_FOUND",
            format!("{path}: not text; bind the file instead of a definition"),
        )
    })?;
    let language = modbit_retrieval::index::language_of(path);
    let symbols =
        modbit_retrieval::symbols::extract_symbols(path, text, language.as_deref(), "", 0);
    let (container, name) = match symbol.rsplit_once("::").or_else(|| symbol.rsplit_once('.')) {
        Some((c, n)) => (Some(c), n),
        None => (None, symbol),
    };
    let matches: Vec<_> = symbols
        .iter()
        .filter(|s| s.name == name)
        .filter(|s| container.is_none_or(|c| s.container.as_deref() == Some(c)))
        .collect();
    match matches.as_slice() {
        [] => Err(refuse(
            "SUBJECT_NOT_FOUND",
            if symbols.is_empty() {
                format!(
                    "{path}: no definitions are indexed for this file; bind the file instead of `{symbol}`"
                )
            } else {
                format!("{path}: no definition named `{symbol}`")
            },
        )),
        [one] => {
            let (start, end) = (one.span.0 as usize, one.span.1 as usize);
            let span = bytes.get(start..end).ok_or_else(|| {
                refuse(
                    "SUBJECT_NOT_FOUND",
                    format!("{path}: `{symbol}` has no span"),
                )
            })?;
            Ok(content_hash(span))
        }
        many => {
            let mut names: Vec<String> = many
                .iter()
                .map(|s| match &s.container {
                    Some(c) => format!("{c}::{}", s.name),
                    None => s.name.clone(),
                })
                .collect();
            names.sort();
            names.dedup();
            Err(refuse(
                "SUBJECT_AMBIGUOUS",
                format!(
                    "{path}: `{symbol}` names {} definitions ({}); name one as `Container::name`",
                    many.len(),
                    names.join(", ")
                ),
            ))
        }
    }
}

/// The current digest of a subject in `root`, with its root-relative path.
fn digest_in(
    policy: &PathPolicy,
    path: &str,
    symbol: Option<&str>,
) -> Result<(String, String), Refusal> {
    let (relative, bytes) = read(policy, path)?;
    let digest = match symbol {
        Some(s) => symbol_digest(&relative, &bytes, s)?,
        None => content_hash(&bytes),
    };
    Ok((relative, digest))
}

/// Bind the named subjects to their content in `root` as it is now. Each is
/// a path and, optionally, a definition in it. Refused, with a typed code,
/// when there are too many, a path does not pass the workspace's path
/// policy, a file or definition is not there, or a name is ambiguous. The
/// result is in path-and-symbol order with duplicates removed, so the same
/// subjects always bind to the same list.
pub fn bind(root: &str, wanted: &[(String, Option<String>)]) -> Result<Vec<Subject>, Refusal> {
    if wanted.len() > MAX_SUBJECTS {
        return Err(refuse(
            "BAD_ARGUMENT",
            format!("an item is bound to at most {MAX_SUBJECTS} subjects"),
        ));
    }
    let policy = PathPolicy::new(Path::new(root), &[])
        .map_err(|e| refuse("SUBJECT_REFUSED", e.to_string()))?;
    let mut out: BTreeMap<(String, String), Subject> = BTreeMap::new();
    for (path, symbol) in wanted {
        let symbol = symbol.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (relative, digest) = digest_in(&policy, path.trim(), symbol)?;
        out.insert(
            (relative.clone(), symbol.unwrap_or_default().to_owned()),
            Subject {
                path: relative,
                symbol: symbol.map(str::to_owned),
                digest,
            },
        );
    }
    Ok(out.into_values().collect())
}

/// The first subject of `subjects` whose content in `root` no longer has
/// its digest — changed, moved away, deleted, or no longer one definition —
/// as `path` or `path#symbol`; `None` when all of them hold.
#[must_use]
pub fn first_changed(root: &str, subjects: &[Subject]) -> Option<String> {
    let Ok(policy) = PathPolicy::new(Path::new(root), &[]) else {
        return subjects.first().map(Subject::label);
    };
    subjects
        .iter()
        .find(|s| {
            digest_in(&policy, &s.path, s.symbol.as_deref())
                .map_or(true, |(_, digest)| digest != s.digest)
        })
        .map(Subject::label)
}

/// Compare the subjects of every bound item of `items` with `root`: per
/// item id, `None` when all of its subjects hold or the first that changed.
/// `None` when there is no workspace to compare with — a bound item is then
/// not offered at all.
pub async fn check<'a>(
    root: Option<&str>,
    items: impl Iterator<Item = &'a MemoryItem>,
) -> Option<BTreeMap<String, Option<String>>> {
    let root = root?.to_owned();
    let bound: Vec<(String, Vec<Subject>)> = items
        .filter(|i| !i.subjects.is_empty())
        .map(|i| (i.id.clone(), i.subjects.clone()))
        .collect();
    if bound.is_empty() {
        return Some(BTreeMap::new());
    }
    tokio::task::spawn_blocking(move || {
        bound
            .into_iter()
            .map(|(id, subjects)| (id, first_changed(&root, &subjects)))
            .collect()
    })
    .await
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (p, text) in files {
            let abs = dir.path().join(p);
            std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
            std::fs::write(abs, text).unwrap();
        }
        dir
    }

    const LIB: &str = "pub fn parse(s: &str) -> usize {\n    s.len()\n}\n\npub fn render(n: usize) -> String {\n    n.to_string()\n}\n";

    #[test]
    fn a_definition_keeps_its_digest_when_the_rest_of_the_file_changes() {
        let dir = root_with(&[("src/lib.rs", LIB)]);
        let root = dir.path().to_str().unwrap();
        let bound = bind(
            root,
            &[
                ("src/lib.rs".into(), Some("parse".into())),
                ("src/lib.rs".into(), None),
            ],
        )
        .unwrap();
        assert_eq!(bound.len(), 2);
        let symbol = bound.iter().find(|s| s.symbol.is_some()).unwrap().clone();
        let file = bound.iter().find(|s| s.symbol.is_none()).unwrap().clone();
        assert_ne!(symbol.digest, file.digest);
        assert_eq!(first_changed(root, &bound), None);
        // Another definition changes, and lines move above the bound one.
        std::fs::write(
            dir.path().join("src/lib.rs"),
            format!(
                "// a note\n\n{}",
                LIB.replace("n.to_string()", "format!(\"{n}\")")
            ),
        )
        .unwrap();
        assert_eq!(first_changed(root, std::slice::from_ref(&symbol)), None);
        assert_eq!(
            first_changed(root, std::slice::from_ref(&file)),
            Some("src/lib.rs".into())
        );
        // The bound definition changes.
        std::fs::write(
            dir.path().join("src/lib.rs"),
            LIB.replace("s.len()", "s.len() + 1"),
        )
        .unwrap();
        assert_eq!(
            first_changed(root, std::slice::from_ref(&symbol)),
            Some("src/lib.rs#parse".into())
        );
        // It is removed, then the file is.
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn render() {}\n").unwrap();
        assert_eq!(
            first_changed(root, std::slice::from_ref(&symbol)),
            Some("src/lib.rs#parse".into())
        );
        std::fs::remove_file(dir.path().join("src/lib.rs")).unwrap();
        assert_eq!(
            first_changed(root, std::slice::from_ref(&file)),
            Some("src/lib.rs".into())
        );
    }

    #[test]
    fn a_subject_outside_the_root_protected_missing_or_ambiguous_is_refused() {
        let dir = root_with(&[
            ("src/lib.rs", LIB),
            (
                "src/two.rs",
                "struct A;\nimpl A {\n    fn new() -> A {\n        A\n    }\n}\nstruct B;\nimpl B {\n    fn new() -> B {\n        B\n    }\n}\n",
            ),
            ("notes.txt", "plain words\n"),
            (".env", "TOKEN=abc\n"),
        ]);
        let root = dir.path().to_str().unwrap();
        let code = |path: &str, symbol: Option<&str>| {
            bind(root, &[(path.into(), symbol.map(str::to_owned))])
                .unwrap_err()
                .0
        };
        assert_eq!(code("../outside.rs", None), "SUBJECT_REFUSED");
        assert_eq!(code("/etc/hosts", None), "SUBJECT_REFUSED");
        assert_eq!(code(".env", None), "SUBJECT_REFUSED");
        assert_eq!(code("src/none.rs", None), "SUBJECT_NOT_FOUND");
        assert_eq!(code("src", None), "SUBJECT_NOT_FOUND");
        assert_eq!(code("src/lib.rs", Some("absent")), "SUBJECT_NOT_FOUND");
        assert_eq!(code("notes.txt", Some("words")), "SUBJECT_NOT_FOUND");
        assert_eq!(code("src/two.rs", Some("new")), "SUBJECT_AMBIGUOUS");
        // A qualified name picks one of them, and a plain file binds.
        let a = bind(root, &[("src/two.rs".into(), Some("A::new".into()))]).unwrap();
        let b = bind(root, &[("src/two.rs".into(), Some("B::new".into()))]).unwrap();
        assert_ne!(a[0].digest, b[0].digest);
        assert!(bind(root, &[("notes.txt".into(), None)]).is_ok());
        let many: Vec<(String, Option<String>)> = (0..=MAX_SUBJECTS)
            .map(|_| ("notes.txt".into(), None))
            .collect();
        assert_eq!(bind(root, &many).unwrap_err().0, "BAD_ARGUMENT");
    }
}
