//! The tree parser, the answers of `cat-file` and the limits. The walk with a
//! real git is tested through the scan (`git_map`).

use super::*;

fn entry(mode: &str, name: &str, id: u8) -> Vec<u8> {
    [mode.as_bytes(), b" ", name.as_bytes(), b"\0", &[id; 20]].concat()
}

/// Trees made up by hand: tree `n` has id `[n; 20]`.
fn listed(trees: &[Vec<u8>], limits: Limits) -> Result<Vec<Vec<u8>>, String> {
    let found = walk(&[vec![0; 20]], Hash::Sha1, limits, &mut |id| {
        trees.get(usize::from(id[0])).cloned().ok_or_else(|| "a folder tree is not in the repository".to_string())
    })?;
    Ok(found[0].to_vec())
}

#[test]
fn submodules_are_found_in_every_folder_and_a_tree_is_read_once() {
    let root = [entry("100644", "a", 9), entry("40000", "one", 1), entry("40000", "two", 1), entry("160000", "z", 9)].concat();
    let shared = [entry("40000", "deep", 2), entry("100755", "run", 9)].concat();
    let trees = [root, shared, entry("160000", "sub", 9)];
    let mut read = 0;
    let found = walk(&[vec![0; 20]], Hash::Sha1, LIMITS, &mut |id| {
        read += 1;
        Ok(trees[usize::from(id[0])].clone())
    })
    .unwrap();
    assert_eq!(found[0].as_slice(), [b"one/deep/sub".to_vec(), b"two/deep/sub".to_vec(), b"z".to_vec()]);
    assert_eq!(read, 3);
}

#[test]
fn a_tree_that_git_would_not_write_is_refused() {
    assert!(parse(&entry("160000", "sub", 1), 20).is_ok());
    for (what, tree) in [
        ("an unknown type", entry("10000", "d", 1)),
        ("no mode", entry("", "d", 1)),
        ("a mode that is not octal", entry("100649", "d", 1)),
        ("a mode that is too long", entry("00100644", "d", 1)),
        ("no name", entry("40000", "", 1)),
        ("a slash", entry("40000", "a/b", 1)),
        ("one dot", entry("40000", ".", 1)),
        ("two dots", entry("160000", "..", 1)),
        ("a git folder", entry("40000", ".git", 1)),
        ("a short id", entry("160000", "d", 1)[..20].to_vec()),
        ("no NUL", b"160000 d".to_vec()),
        ("no space", b"160000".to_vec()),
    ] {
        assert!(parse(&tree, 20).is_err(), "{what}");
    }
}

/// Old trees have modes git no longer writes.
#[test]
fn a_mode_counts_by_its_type_bits() {
    for (mode, submodule, folder) in [
        ("100664", false, false),
        ("100600", false, false),
        ("040000", false, true),
        ("40755", false, true),
        ("160755", true, false),
        ("120000", false, false),
    ] {
        let tree = entry(mode, "d", 1);
        let items = parse(&tree, 20).unwrap_or_else(|e| panic!("{mode}: {e}"));
        assert_eq!(matches!(items.first(), Some(Item::Submodule(_))), submodule, "{mode}");
        assert_eq!(matches!(items.first(), Some(Item::Folder(..))), folder, "{mode}");
    }
}

#[test]
fn a_tree_has_to_fit_its_id() {
    let t = tempfile::tempdir().unwrap();
    for (format, hash) in [("sha1", Hash::Sha1), ("sha256", Hash::Sha256)] {
        let repo = t.path().join(format);
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(t.path()).output().unwrap();
            assert!(out.status.success(), "{args:?}");
            out.stdout
        };
        git(&["init", "-q", &format!("--object-format={format}"), format]);
        std::fs::write(repo.join("f"), "x").unwrap();
        let at = repo.to_str().unwrap().to_string();
        git(&["-C", &at, "add", "f"]);
        let id = String::from_utf8(git(&["-C", &at, "write-tree"])).unwrap().trim().to_string();
        let tree = git(&["-C", &at, "cat-file", "tree", &id]);
        let id: Vec<u8> = (0..id.len() / 2).map(|n| u8::from_str_radix(&id[2 * n..2 * n + 2], 16).unwrap()).collect();
        check_id(hash, &id, &tree).unwrap();
        let mut other = tree.clone();
        other[0] ^= 1;
        assert!(check_id(hash, &id, &other).unwrap_err().contains("does not fit"), "{format}");
    }
}

#[test]
fn the_oldest_answers_go_when_the_memory_is_full() {
    let answer = |n: usize| -> Below { Arc::new(vec![vec![b'a'; n]]) };
    let one = Cache::cost(&[0; 20], &answer(10));
    let mut cache = Cache::new(3 * one, 100);
    for id in 0..4u8 {
        cache.insert(&[id; 20], &answer(10));
    }
    assert!(cache.get(&[0; 20]).is_none());
    for id in 1..4u8 {
        assert!(cache.get(&[id; 20]).is_some(), "{id}");
    }
    assert!(cache.bytes <= 3 * one);
    // One too large for all of it is not taken, and drives nothing out.
    cache.insert(&[9; 20], &answer(4 * one));
    assert!(cache.get(&[9; 20]).is_none() && cache.get(&[1; 20]).is_some());
    // The number of entries is bounded too.
    let mut cache = Cache::new(usize::MAX, 2);
    for id in 0..3u8 {
        cache.insert(&[id; 20], &answer(1));
    }
    assert!(cache.get(&[0; 20]).is_none() && cache.get(&[1; 20]).is_some() && cache.answers.len() == 2);
}

#[test]
fn a_walk_that_fails_leaves_what_it_listed_for_the_next() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let t = tempfile::tempdir().unwrap();
    let out = Command::new("git").args(["init", "-q"]).current_dir(t.path()).output().unwrap();
    assert!(out.status.success());
    let made = |entries: &str| -> Vec<u8> {
        let mut git = Command::new("git")
            .args(["mktree", "--missing"])
            .current_dir(t.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        git.stdin.take().unwrap().write_all(entries.as_bytes()).unwrap();
        let out = git.wait_with_output().unwrap();
        assert!(out.status.success(), "{entries}");
        let id = String::from_utf8(out.stdout).unwrap().trim().to_string();
        (0..id.len() / 2).map(|n| u8::from_str_radix(&id[2 * n..2 * n + 2], 16).unwrap()).collect()
    };
    // A name no other test uses, as the memory is shared.
    let done = made(&format!("160000 commit {}\tkept-from-a-failed-walk\n", "1".repeat(40)));
    let root = made(&format!("040000 tree {}\ta\n040000 tree {}\tb\n", hex(&done), "2".repeat(40)));
    let error = from_git(t.path(), Hash::Sha1, vec![root], false, TIME_LIMIT).unwrap_err();
    assert!(error.contains("not in the repository"), "{error}");
    let (found, _) = walk_keeping(&[done], Hash::Sha1, LIMITS, true, &mut |_| Err("read again".to_string()));
    assert_eq!(found.unwrap()[0].as_slice(), [b"kept-from-a-failed-walk".to_vec()]);
}

#[test]
fn a_packed_refs_file_too_large_to_read_counts_as_replacing() {
    let t = tempfile::tempdir().unwrap();
    let packed = std::fs::File::create(t.path().join("packed-refs")).unwrap();
    assert!(!has_replaced_objects(t.path()).unwrap());
    packed.set_len(LIMITS.bytes + 1).unwrap();
    assert!(has_replaced_objects(t.path()).unwrap());
}

#[test]
fn changed_and_cut_trees_never_panic() {
    let tree = [entry("40000", "one", 1), entry("160000", "sub", 2), entry("100644", "file", 3)].concat();
    for length in 0..tree.len() {
        let _ = parse(&tree[..length], 20);
        let _ = parse(&tree[..length], 32);
    }
    for at in 0..tree.len() {
        for value in [0u8, b' ', b'/', b'.', b'4', 0xff] {
            let mut changed = tree.clone();
            changed[at] = value;
            let _ = parse(&changed, 20);
        }
    }
}

#[test]
fn every_limit_ends_as_an_error() {
    // Tree 0 holds tree 1, which holds tree 0 again.
    let cycle = [entry("40000", "a", 1), entry("40000", "b", 0)];
    assert!(listed(&cycle, LIMITS).unwrap_err().contains("nested too deeply"));
    let chain = [entry("40000", "a", 1), entry("40000", "a", 2), entry("160000", "s", 9)];
    assert!(listed(&chain, LIMITS).is_ok());
    assert!(listed(&chain, Limits { depth: 2, ..LIMITS }).unwrap_err().contains("nested too deeply"));
    let two_folders = [[entry("40000", "a", 1), entry("40000", "b", 2)].concat(), Vec::new(), entry("100644", "f", 9)];
    assert!(listed(&two_folders, Limits { trees: 1, ..LIMITS }).unwrap_err().contains("too many folder trees"));
    let many = [[entry("160000", "a", 9), entry("160000", "b", 9)].concat()];
    assert!(listed(&many, Limits { found: 1, ..LIMITS }).unwrap_err().contains("too many submodules"));
    assert!(listed(&many, Limits { paths: 1, ..LIMITS }).unwrap_err().contains("too many submodules"));
}

#[test]
fn an_answer_has_to_be_the_one_asked_for() {
    let asked = "ab".repeat(20);
    let answer = |text: &str, left: u64| {
        let mut left = left;
        read_answer(&mut text.as_bytes(), &asked, &mut left)
    };
    assert_eq!(answer(&format!("{asked} tree 2\nxy\n"), 2).unwrap(), b"xy");
    for text in [
        format!("{} tree 2\nxy\n", "cd".repeat(20)),
        format!("{asked} blob 2\nxy\n"),
        format!("{asked} tree 3\nxy\n"),
        format!("{asked} tree 1\nxy\n"),
        format!("{asked} tree x\n"),
        format!("{asked} tree 2 more\nxy\n"),
        format!("{asked} tree 2"),
        String::new(),
    ] {
        assert!(answer(&text, 100).is_err(), "{text:?}");
    }
    assert!(answer(&format!("{asked} missing\n"), 100).unwrap_err().contains("not in the repository"));
    assert!(answer(&format!("{asked} tree 2\nxy\n"), 1).unwrap_err().contains("too large"));
}

#[test]
fn git_that_takes_too_long_is_given_up() {
    let t = tempfile::tempdir().unwrap();
    let out = std::process::Command::new("git").args(["init", "-q"]).current_dir(t.path()).output().unwrap();
    assert!(out.status.success());
    let error = from_git(t.path(), Hash::Sha1, vec![vec![1; 20]], false, Duration::ZERO).unwrap_err();
    assert!(error.contains("took too long") && is_too_much(&error), "{error}");
}
