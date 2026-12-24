//! The reader against `git ls-files`, and against damaged files. git runs
//! only here, in temp repositories, without the user's or system's settings.

use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

const GITLINK: u32 = 0o160000;

struct Repo {
    dir: tempfile::TempDir,
    hash: Hash,
}

impl Repo {
    fn new(hash: Hash) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("no-settings"), "").unwrap();
        let repo = Repo { dir, hash };
        let format = match hash {
            Hash::Sha1 => "sha1",
            Hash::Sha256 => "sha256",
        };
        repo.git(&["init", "-q", &format!("--object-format={format}")]);
        repo
    }

    fn git_dir(&self) -> PathBuf {
        self.dir.path().join(".git")
    }

    fn run(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new("git")
            .current_dir(self.dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.dir.path().join("no-settings"))
            .args(["-c", "core.autocrlf=false", "-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(["-c", "splitIndex.maxPercentChange=100"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    fn git(&self, args: &[&str]) -> Vec<u8> {
        self.run(args, b"")
    }

    /// An object to point entries at.
    fn blob(&self) -> String {
        String::from_utf8(self.run(&["hash-object", "-w", "--stdin"], b"text")).unwrap().trim().to_string()
    }

    /// Entries without files, as `<mode> <id> <stage>\t<path>` lines.
    fn add(&self, entries: &[(&str, u8, String)]) {
        let id = self.blob();
        let lines: String = entries.iter().map(|(mode, stage, path)| format!("{mode} {id} {stage}\t{path}\0")).collect();
        self.run(&["update-index", "-z", "--index-info"], lines.as_bytes());
    }

    fn version(&self) -> u32 {
        be32(&std::fs::read(self.git_dir().join("index")).unwrap()[4..8])
    }

    fn all(&self) -> Result<Vec<Entry>, Unreadable> {
        read(&self.git_dir(), self.hash, |_| true)
    }

    /// The reader gives exactly what `git ls-files -s` lists.
    fn agrees(&self, extra: &[&str]) -> Vec<Entry> {
        let listed = self.git(&[&["ls-files", "-s", "-z"][..], extra].concat());
        let entries = self.all().unwrap();
        let read: Vec<u8> = entries
            .iter()
            .flat_map(|e| {
                let id: String = e.id.iter().map(|b| format!("{b:02x}")).collect();
                let mut line = format!("{:06o} {id} {}\t", e.mode, e.stage).into_bytes();
                line.extend_from_slice(&e.path);
                line.push(0);
                line
            })
            .collect();
        assert_eq!(String::from_utf8_lossy(&read), String::from_utf8_lossy(&listed));
        entries
    }
}

/// Plain files, a conflict, long names, a submodule and a skipped one.
fn mixed(repo: &Repo) {
    let long = format!("{}/end", "a-folder-with-a-long-name/".repeat(200).trim_end_matches('/'));
    assert!(long.len() > 0x0fff);
    repo.add(&[
        ("100644", 0, "a.txt".into()),
        ("100755", 0, "dir/run.sh".into()),
        ("120000", 0, "dir/link".into()),
        ("100644", 1, "clash".into()),
        ("100644", 2, "clash".into()),
        ("100644", 3, "clash".into()),
        ("100644", 0, long.clone()),
        ("100644", 0, format!("{long}2")),
        ("100644", 0, "z".into()),
    ]);
    let commit = "1".repeat(repo.hash.len() * 2);
    for path in ["lib", "vendor/other", "skipped"] {
        repo.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{commit},{path}")]);
    }
}

/// Every submodule and folder that may hold one, marked.
fn submodules(repo: &Repo) -> Vec<String> {
    let text = |path| String::from_utf8(path).unwrap();
    submodules_of(repo)
        .unwrap()
        .into_iter()
        .map(|found| match found {
            Found::Submodule { path, skipped: false } => text(path),
            Found::Submodule { path, skipped: true } => format!("{} (skipped)", text(path)),
            Found::SparseFolder { path, .. } => format!("{} (folder)", text(path)),
        })
        .collect()
}

fn submodules_of(repo: &Repo) -> Result<Vec<Found>, Unreadable> {
    super::submodules(&repo.git_dir(), repo.hash)
}

#[test]
fn versions_2_to_4_read_as_git_lists_them() {
    for hash in [Hash::Sha1, Hash::Sha256] {
        let repo = Repo::new(hash);
        mixed(&repo);
        assert_eq!(repo.version(), 2);
        repo.agrees(&[]);
        assert_eq!(submodules(&repo), ["lib", "skipped", "vendor/other"]);

        // Version 3 is what git writes once an entry needs the second flags.
        std::fs::write(repo.dir.path().join("later.txt"), "x").unwrap();
        repo.git(&["add", "--intent-to-add", "later.txt"]);
        repo.git(&["update-index", "--skip-worktree", "skipped"]);
        assert_eq!(repo.version(), 3);
        let entries = repo.agrees(&[]);
        assert!(entries.iter().any(|e| e.skip_worktree && e.path == b"skipped"));
        assert_eq!(submodules(&repo), ["lib", "skipped (skipped)", "vendor/other"]);

        repo.git(&["update-index", "--index-version", "4"]);
        assert_eq!(repo.version(), 4);
        repo.agrees(&[]);
        assert_eq!(submodules(&repo), ["lib", "skipped (skipped)", "vendor/other"]);
    }
}

#[test]
fn a_thousand_entries_and_an_empty_index() {
    let repo = Repo::new(Hash::Sha1);
    assert!(repo.all().unwrap().is_empty());
    let entries: Vec<_> = (0..1000).map(|i| ("100644", 0, format!("d{}/file-{i}", i % 7))).collect();
    repo.add(&entries);
    assert_eq!(repo.agrees(&[]).len(), 1000);
    repo.git(&["update-index", "--index-version", "4"]);
    assert_eq!(repo.agrees(&[]).len(), 1000);
}

/// A split index whose own part replaces, removes and adds entries.
fn split(repo: &Repo, version: &str) {
    mixed(repo);
    let many: Vec<_> = (0..300).map(|i| ("100644", 0, format!("many/{i:03}"))).collect();
    repo.add(&many);
    repo.git(&["update-index", "--index-version", version]);
    repo.git(&["update-index", "--split-index"]);
    let commit = "2".repeat(repo.hash.len() * 2);
    // Replaced: a file becomes a submodule, a submodule becomes a file.
    repo.git(&["update-index", "--cacheinfo", &format!("160000,{commit},many/007")]);
    let id = repo.blob();
    repo.git(&["update-index", "--cacheinfo", &format!("100644,{id},lib")]);
    repo.git(&["update-index", "--force-remove", "vendor/other", "many/100", "many/299", "a.txt"]);
    repo.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{commit},added/module")]);
}

fn shared_file(repo: &Repo) -> PathBuf {
    std::fs::read_dir(repo.git_dir())
        .unwrap()
        .map(|f| f.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("sharedindex."))
        .expect("git made no shared index")
}

#[test]
fn a_split_index_reads_as_git_lists_it() {
    for (hash, version) in [(Hash::Sha1, "2"), (Hash::Sha1, "4"), (Hash::Sha256, "2")] {
        let repo = Repo::new(hash);
        split(&repo, version);
        // The index itself holds only the changes.
        let own = std::fs::metadata(repo.git_dir().join("index")).unwrap().len();
        assert!(own < std::fs::metadata(shared_file(&repo)).unwrap().len() / 4, "not split");
        repo.agrees(&[]);
        assert_eq!(submodules(&repo), ["added/module", "many/007", "skipped"]);
    }
}

#[test]
fn a_sparse_index_reads_as_git_lists_it() {
    let repo = Repo::new(Hash::Sha1);
    for path in ["kept/a", "left/out/b", "left/out/c", "withmodule/d", "top"] {
        let file = repo.dir.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, path).unwrap();
    }
    repo.git(&["add", "-A"]);
    let commit = "1".repeat(40);
    repo.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{commit},withmodule/sub")]);
    repo.git(&["commit", "-q", "-m", "c"]);
    repo.git(&["sparse-checkout", "init", "--cone", "--sparse-index"]);
    repo.git(&["sparse-checkout", "set", "kept"]);
    let entries = repo.agrees(&["--sparse"]);
    assert!(entries.iter().any(|e| e.mode == 0o040000 && e.path == b"left/"), "not sparse: {entries:?}");
    assert_eq!(submodules(&repo), ["left/ (folder)", "withmodule/sub (skipped)"]);
}

#[test]
fn a_cut_file_is_refused_at_every_length() {
    let small = |repo: &Repo| {
        repo.add(&[("100644", 0, "a".into()), ("100644", 0, "dir/b".into())]);
        repo.git(&["write-tree"]); // Puts an extension in the index.
    };
    for version in ["2", "4"] {
        let repo = Repo::new(Hash::Sha1);
        small(&repo);
        repo.git(&["update-index", "--index-version", version]);
        let index = repo.git_dir().join("index");
        let whole = std::fs::read(&index).unwrap();
        repo.agrees(&[]);
        for length in 0..whole.len() {
            std::fs::write(&index, &whole[..length]).unwrap();
            assert!(repo.all().is_err(), "length {length} of {} was read", whole.len());
        }
    }
}

#[test]
fn a_split_index_without_its_whole_shared_file_is_refused() {
    let repo = Repo::new(Hash::Sha1);
    split(&repo, "2");
    let shared = shared_file(&repo);
    let whole = std::fs::read(&shared).unwrap();
    // git makes the shared file read-only.
    std::fs::remove_file(&shared).unwrap();
    let error = repo.all().unwrap_err();
    assert_eq!(error.file, shared);
    assert!(error.why.contains("missing"), "{error}");
    for length in (0..whole.len()).step_by(97).chain([whole.len() - 1]) {
        std::fs::write(&shared, &whole[..length]).unwrap();
        assert!(repo.all().is_err(), "length {length}");
    }
    // Another repository's shared index under this name.
    let other = Repo::new(Hash::Sha1);
    split(&other, "4");
    std::fs::write(&shared, std::fs::read(shared_file(&other)).unwrap()).unwrap();
    assert!(repo.all().is_err());
}

/// Every byte changed in turn. With the checksum in place each change is
/// refused. Without one (`index.skipHash`) the reader may read something
/// else, but must not panic.
#[test]
fn changed_bytes_are_refused_and_never_panic() {
    let plain = Repo::new(Hash::Sha1);
    plain.add(&[("100644", 0, "a".into()), ("160000", 0, "lib".into()), ("100644", 0, "dir/b".into())]);
    let split_one = Repo::new(Hash::Sha1);
    split(&split_one, "4");
    for repo in [&plain, &split_one] {
        for version in ["as it is", "4"] {
            if version == "4" {
                repo.git(&["update-index", "--index-version", "4"]);
            }
            let index = repo.git_dir().join("index");
            let whole = std::fs::read(&index).unwrap();
            let end = whole.len() - 20;
            for at in 0..end {
                for change in [0x01u8, 0x80, 0xff] {
                    let mut bytes = whole.clone();
                    bytes[at] ^= change;
                    std::fs::write(&index, &bytes).unwrap();
                    assert!(repo.all().is_err(), "byte {at} changed by {change:#x} was read");
                    bytes[end..].fill(0);
                    std::fs::write(&index, &bytes).unwrap();
                    let _ = repo.all();
                }
            }
            std::fs::write(&index, &whole).unwrap();
        }
    }
}

/// An index made by hand, with a correct checksum.
fn by_hand(repo: &Repo, mut bytes: Vec<u8>) -> Result<Vec<Entry>, Unreadable> {
    let checksum = Sha1::digest(&bytes);
    bytes.extend_from_slice(&checksum);
    std::fs::write(repo.git_dir().join("index"), bytes).unwrap();
    repo.all()
}

fn header(version: u32, entries: u32) -> Vec<u8> {
    [b"DIRC".as_slice(), &version.to_be_bytes(), &entries.to_be_bytes()].concat()
}

#[test]
fn what_is_too_large_or_unknown_is_refused() {
    let repo = Repo::new(Hash::Sha1);
    assert_eq!(by_hand(&repo, header(2, 0)).unwrap(), []);
    for (bytes, why) in [
        (header(1, 0), "version 1"),
        (header(5, 0), "version 5"),
        (header(2, 5_000_001), "more than 5000000"),
        (header(2, u32::MAX), "more than 5000000"),
        (header(2, 5_000_000), "cut off"),
        ([header(2, 0), b"abcd\0\0\0\0".to_vec()].concat(), "does not know"),
        ([header(2, 0), b"TREE\xff\xff\xff\xff".to_vec()].concat(), "cut off"),
        (b"NOPE\0\0\0\x02\0\0\0\0".to_vec(), "not a git index"),
    ] {
        let error = by_hand(&repo, bytes).unwrap_err();
        assert!(error.why.contains(why), "{why}: {error}");
    }
    // An extension git marks as optional is passed over.
    assert!(by_hand(&repo, [header(2, 0), b"ABCD\0\0\0\x01x".to_vec()].concat()).is_ok());

    let index = repo.git_dir().join("index");
    let file = std::fs::File::create(&index).unwrap();
    file.set_len(MAX_FILE + 1).unwrap();
    drop(file);
    let error = repo.all().unwrap_err();
    assert!(error.why.contains("larger than 512 MB"), "{error}");

    std::fs::remove_file(&index).unwrap();
    assert_eq!(repo.all().unwrap(), []);
    std::fs::create_dir(&index).unwrap();
    assert!(repo.all().unwrap_err().why.contains("not a file"));
}

/// One version 2 entry: a submodule at `path`, or nameless.
fn entry_bytes(path: &[u8]) -> Vec<u8> {
    let mut e = vec![0u8; 62];
    e[24..28].copy_from_slice(&GITLINK.to_be_bytes());
    e[60..62].copy_from_slice(&(path.len().min(0x0fff) as u16).to_be_bytes());
    e.extend_from_slice(path);
    e.resize((62 + path.len() + 8) & !7, 0);
    e
}

/// A serialised bitmap from its run-length and literal words.
fn words(words: &[u64]) -> Vec<u8> {
    let mut out = [0u32.to_be_bytes(), (words.len() as u32).to_be_bytes()].concat();
    words.iter().for_each(|w| out.extend_from_slice(&w.to_be_bytes()));
    out.extend_from_slice(&0u32.to_be_bytes());
    out
}

/// A bitmap with these positions, all below 64.
fn bits(positions: &[u8]) -> Vec<u8> {
    let word = positions.iter().fold(0u64, |w, p| w | 1 << p);
    words(&[1 << 33, word])
}

#[test]
fn a_split_index_may_only_change_entries_the_shared_one_has() {
    let repo = Repo::new(Hash::Sha1);
    let mut shared = [header(2, 1), entry_bytes(b"m")].concat();
    let checksum = Sha1::digest(&shared);
    shared.extend_from_slice(&checksum);
    let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(repo.git_dir().join(format!("sharedindex.{hex}")), shared).unwrap();

    let split = |own: &[&[u8]], delete: Vec<u8>, replace: Vec<u8>| {
        let link = [checksum.to_vec(), delete, replace].concat();
        let mut index = header(2, own.len() as u32);
        own.iter().for_each(|path| index.extend(entry_bytes(path)));
        index.extend_from_slice(b"link");
        index.extend_from_slice(&(link.len() as u32).to_be_bytes());
        index.extend(link);
        by_hand(&repo, index).map(|entries| entries.into_iter().map(|e| e.path).collect::<Vec<_>>())
    };
    assert_eq!(split(&[], bits(&[]), bits(&[])).unwrap(), [b"m".to_vec()]);
    assert!(split(&[], bits(&[0]), bits(&[])).unwrap().is_empty());
    assert_eq!(split(&[b""], bits(&[]), bits(&[0])).unwrap(), [b"m".to_vec()]);
    assert_eq!(split(&[b"n"], bits(&[]), bits(&[])).unwrap(), [b"m".to_vec(), b"n".to_vec()]);
    for (what, got) in [
        ("removes past the end", split(&[], bits(&[1]), bits(&[]))),
        ("replaces past the end", split(&[b""], bits(&[]), bits(&[1]))),
        ("removes and replaces one", split(&[b""], bits(&[0]), bits(&[0]))),
        ("replaces with nothing", split(&[], bits(&[]), bits(&[0]))),
        ("a nameless entry too many", split(&[b""], bits(&[]), bits(&[]))),
        // A run of 4 billion words of ones.
        ("an endless bitmap", split(&[], words(&[1 | 0xffff_ffff << 1]), bits(&[]))),
    ] {
        assert!(got.is_err(), "{what}: {got:?}");
    }
}

/// The bitmaps are held in memory, so their size has its own bound.
#[test]
fn a_bitmap_past_the_entry_cap_is_refused() {
    let word = |w: &[u64]| Bits::ewah(&mut words(w).as_slice()).map(|b| b.end());
    assert_eq!(word(&[1 | 2 << 1]).unwrap(), 128);
    // 100,000 words of ones are 6,400,000 positions.
    assert!(word(&[1 | 100_000 << 1]).is_err());
    // One literal word after a run that ends at the cap.
    assert!(word(&[100_000 << 1 | 1 << 33, 1]).is_err());
}

#[test]
fn a_nameless_entry_or_an_endless_name_is_refused() {
    let repo = Repo::new(Hash::Sha1);
    for path in [b"".to_vec(), vec![b'a'; MAX_PATH + 1]] {
        let error = by_hand(&repo, [header(2, 1), entry_bytes(&path)].concat()).unwrap_err();
        assert!(error.why.contains("damaged"), "{error}");
    }
    assert_eq!(by_hand(&repo, [header(2, 1), entry_bytes(&[b'a'; MAX_PATH])].concat()).unwrap().len(), 1);
}

/// git looks at the type bits alone.
#[test]
fn any_mode_of_the_submodule_type_is_a_submodule() {
    for mode in [0o160000u32, 0o160644, 0o160755, 0o160001, 0o360000] {
        let repo = Repo::new(Hash::Sha1);
        by_hand(&repo, [header(2, 2), with_mode(b"a", 0o100644), with_mode(b"lib", mode)].concat()).unwrap();
        repo.agrees(&[]);
        assert_eq!(submodules(&repo), ["lib"], "{mode:o}");
    }
}

fn with_mode(path: &[u8], mode: u32) -> Vec<u8> {
    let mut e = entry_bytes(path);
    e[24..28].copy_from_slice(&mode.to_be_bytes());
    e
}

fn extension(name: &[u8], data: &[u8]) -> Vec<u8> {
    [name, &(data.len() as u32).to_be_bytes(), data].concat()
}

/// An `EOIE` record saying the entries end at `offset`, over `before`.
fn end_record(offset: usize, before: &[u8]) -> Vec<u8> {
    let hash = Sha1::digest(&before[..8]);
    extension(b"EOIE", &[&(offset as u32).to_be_bytes()[..], &hash].concat())
}

/// git goes where the record says instead of walking there.
#[test]
fn an_end_record_that_points_elsewhere_is_refused() {
    let repo = Repo::new(Hash::Sha1);
    let entries = [header(2, 1), entry_bytes(b"a")].concat();
    let passed_over = extension(b"ABCD", &[0; 40]);
    let file = |offset| [entries.clone(), passed_over.clone(), end_record(offset, &passed_over)].concat();
    assert_eq!(by_hand(&repo, file(entries.len())).unwrap().len(), 1);
    for offset in [entries.len() + 8, entries.len() - 8, 12] {
        let error = by_hand(&repo, file(offset)).unwrap_err();
        assert!(error.why.contains("damaged"), "{offset}: {error}");
    }
    // At git's place inside another record, where the walk does not see it.
    let hidden = extension(b"ABCD", &end_record(12, &passed_over));
    assert!(by_hand(&repo, [entries.clone(), hidden].concat()).is_err());
}

#[test]
fn an_offset_table_has_to_follow_the_entries() {
    let repo = Repo::new(Hash::Sha1);
    let table = |blocks: &[(usize, u32)]| {
        let mut data = 1u32.to_be_bytes().to_vec();
        for (place, entries) in blocks {
            data.extend_from_slice(&(*place as u32).to_be_bytes());
            data.extend_from_slice(&entries.to_be_bytes());
        }
        extension(b"IEOT", &data)
    };
    let one = entry_bytes(b"a");
    let entries = [header(2, 3), one.clone(), entry_bytes(b"b"), entry_bytes(b"c")].concat();
    let (first, second) = (12, 12 + one.len());
    let file = |blocks: &[(usize, u32)]| [entries.clone(), table(blocks)].concat();
    assert_eq!(by_hand(&repo, file(&[(first, 1), (second, 2)])).unwrap().len(), 3);
    for (what, blocks) in [
        ("not at an entry", &[(first, 1), (second + 8, 2)][..]),
        ("an entry left out", &[(first, 1), (second + one.len(), 1)]),
        ("too few", &[(first, 1), (second, 1)]),
        ("too many", &[(first, 1), (second, 3)]),
        ("an empty block", &[(first, 0), (first, 3)]),
        ("no blocks", &[]),
    ] {
        assert!(by_hand(&repo, file(blocks)).is_err(), "{what}");
    }
    assert!(by_hand(&repo, [file(&[(first, 3)]), table(&[(first, 3)])].concat()).is_err());

    // Version 4: the second name keeps one byte, or none, of the first.
    let v4 = |strip: u8, rest: &[u8]| {
        let mut head = entry_bytes(b"ab")[..62].to_vec();
        head.extend_from_slice(&[0, b'a', b'b', 0]);
        let second = 12 + head.len();
        head.extend_from_slice(&entry_bytes(b"ac")[..62]);
        head.extend_from_slice(&[&[strip][..], rest, &[0]].concat());
        by_hand(&repo, [header(4, 2), head, table(&[(12, 1), (second, 1)])].concat())
    };
    assert_eq!(v4(2, b"ac").unwrap()[1].path, b"ac");
    assert!(v4(1, b"c").is_err());
}

#[test]
fn the_records_git_writes_for_threads_are_read() {
    for version in ["2", "4"] {
        let repo = Repo::new(Hash::Sha1);
        repo.git(&["config", "index.threads", "4"]);
        let many: Vec<_> = (0..45_000).map(|i| ("100644", 0, format!("d{:03}/file-{i}", i % 97))).collect();
        repo.add(&many);
        repo.git(&["update-index", "--index-version", version]);
        let bytes = std::fs::read(repo.git_dir().join("index")).unwrap();
        for name in [b"IEOT", b"EOIE"] {
            assert!(bytes.windows(4).any(|w| w == name), "git wrote no {name:?}");
        }
        assert_eq!(repo.agrees(&[]).len(), 45_000);
    }
}

/// Version 4 names share their beginnings: a small file can name a lot.
#[test]
fn names_that_take_too_much_memory_are_refused() {
    let repo = Repo::new(Hash::Sha1);
    let many = |count: u32, mode: u32| {
        let mut bytes = header(4, count);
        for i in 0..count {
            let mut e = entry_bytes(b"")[..62].to_vec();
            e[24..28].copy_from_slice(&mode.to_be_bytes());
            e[60..62].copy_from_slice(&0x0fffu16.to_be_bytes());
            e.push(0);
            if i == 0 {
                e.extend(vec![b'a'; MAX_PATH]);
            }
            e.push(0);
            bytes.extend(e);
        }
        bytes
    };
    let fits = (MAX_HELD / (MAX_PATH + HELD_EACH)) as u32;
    assert_eq!(by_hand(&repo, many(fits, GITLINK)).unwrap().len(), fits as usize);
    let error = by_hand(&repo, many(fits + 1, GITLINK)).unwrap_err();
    assert!(error.why.contains("names take more than 128 MB"), "{error}");

    // A split index holds all of its own entries, submodules or not.
    let shared = [header(2, 0), Vec::new()].concat();
    let checksum = Sha1::digest(&shared);
    let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(repo.git_dir().join(format!("sharedindex.{hex}")), [shared, checksum.to_vec()].concat()).unwrap();
    let split = [many(fits + 1, 0o100644), extension(b"link", &[checksum.to_vec(), bits(&[]), bits(&[])].concat())].concat();
    let _ = by_hand(&repo, split);
    let error = submodules_of(&repo).unwrap_err();
    assert!(error.why.contains("names take more than"), "{error}");
}

/// A split index of `paths`, over a shared index of these bytes.
fn split_by_hand(repo: &Repo, shared: Vec<u8>, paths: &[&[u8]]) -> Vec<u8> {
    let checksum = Sha1::digest(&shared);
    let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(repo.git_dir().join(format!("sharedindex.{hex}")), [shared, checksum.to_vec()].concat()).unwrap();
    let mut index = header(2, paths.len() as u32);
    paths.iter().for_each(|path| index.extend(entry_bytes(path)));
    index.extend(extension(b"link", &[checksum.to_vec(), bits(&[]), bits(&[])].concat()));
    index
}

#[test]
fn a_split_index_that_changes_between_its_two_reads_is_refused() {
    let repo = Repo::new(Hash::Sha1);
    let shared = [header(2, 1), entry_bytes(b"m")].concat();
    let other = split_by_hand(&repo, shared.clone(), &[b"other"]);
    let other = [other.clone(), Sha1::digest(&other).to_vec()].concat();
    let index = split_by_hand(&repo, shared, &[b"first"]);
    by_hand(&repo, index).unwrap();
    let file = repo.git_dir().join("index");
    let error = read(&repo.git_dir(), repo.hash, |_| {
        std::fs::write(&file, &other).unwrap();
        true
    })
    .unwrap_err();
    assert!(error.why.contains("changed while being read"), "{error}");
}

#[test]
fn entries_and_records_git_would_not_write_are_refused() {
    let repo = Repo::new(Hash::Sha1);
    let one = |entry: Vec<u8>| [header(2, 1), entry].concat();
    assert!(by_hand(&repo, one(entry_bytes(b"ab"))).is_ok());
    let changed = |at: usize, value: u8| {
        let mut e = entry_bytes(b"ab");
        e[at] = value;
        one(e)
    };
    for (what, bytes) in [
        ("a shorter name length", changed(61, 1)),
        ("a longer name length", changed(61, 3)),
        ("padding that is not zero", changed(65, 1)),
        ("the second flags in version 2", one(second_flags(b"ab", 0o100644, 0))),
    ] {
        assert!(by_hand(&repo, bytes).is_err(), "{what}");
    }

    let shared = || [header(2, 1), entry_bytes(b"m")].concat();
    let split = split_by_hand(&repo, shared(), &[]);
    assert!(by_hand(&repo, split.clone()).is_ok());
    let link = split[12..].to_vec();
    assert!(by_hand(&repo, [split.clone(), link.clone()].concat()).is_err(), "two link records");
    for (what, shared) in [
        ("a shared index with a link of its own", [shared(), link].concat()),
        ("a nameless entry in the shared index", [header(2, 1), entry_bytes(b"")].concat()),
    ] {
        let index = split_by_hand(&repo, shared, &[]);
        assert!(by_hand(&repo, index).is_err(), "{what}");
    }
}

#[cfg(unix)]
#[test]
fn a_pipe_in_the_place_of_the_index_is_not_waited_for() {
    let repo = Repo::new(Hash::Sha1);
    let index = repo.git_dir().join("index");
    let _ = std::fs::remove_file(&index);
    let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(index.as_os_str())).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(repo.all().unwrap_err().why.contains("not a file"));
}

/// `cargo test --release -- --ignored a_million --nocapture`
#[test]
#[ignore = "prints how long a large index takes"]
fn time_to_read_a_million_entries() {
    let repo = Repo::new(Hash::Sha1);
    let mut bytes = header(2, 1_000_000);
    for i in 0..1_000_000 {
        bytes.extend(with_mode(format!("folder-{:04}/a-file-{i:07}", i / 1000).as_bytes(), 0o100644));
    }
    by_hand(&repo, bytes).unwrap();
    println!("file {} MB", std::fs::metadata(repo.git_dir().join("index")).unwrap().len() >> 20);
    for _ in 0..3 {
        let t = std::time::Instant::now();
        assert!(submodules_of(&repo).unwrap().is_empty());
        println!("submodules of 1,000,000 entries: {:?}", t.elapsed());
    }
}

/// A version 3 entry: `entry_bytes` with the second flags.
fn second_flags(path: &[u8], mode: u32, more: u16) -> Vec<u8> {
    let mut e = with_mode(path, mode)[..62].to_vec();
    e[60] |= 0x40;
    e.extend_from_slice(&more.to_be_bytes());
    e.extend_from_slice(path);
    e.resize((64 + path.len() + 8) & !7, 0);
    e
}

#[test]
fn a_folder_entry_is_taken_only_as_git_writes_it() {
    const SKIP: u16 = 0x4000;
    let repo = Repo::new(Hash::Sha1);
    let file = |entry: Vec<u8>, sparse: bool| {
        let mut bytes = [header(3, 1), entry].concat();
        if sparse {
            bytes.extend(extension(b"sdir", b""));
        }
        by_hand(&repo, bytes)
    };
    assert_eq!(file(second_flags(b"d/", 0o040000, SKIP), true).unwrap().len(), 1);
    assert_eq!(submodules(&repo), ["d/ (folder)"]);
    for (what, got) in [
        ("another mode", file(second_flags(b"d/", 0o040755, SKIP), true)),
        ("a name without a slash", file(second_flags(b"d", 0o040000, SKIP), true)),
        ("not marked as left out", file(second_flags(b"d/", 0o040000, 0), true)),
        ("an index that is not sparse", file(second_flags(b"d/", 0o040000, SKIP), false)),
    ] {
        assert!(got.is_err(), "{what}: {got:?}");
    }
}


/// The shared entries a split index keeps are counted while they are merged.
#[test]
fn the_memory_limit_holds_while_a_shared_index_is_merged() {
    let repo = Repo::new(Hash::Sha1);
    let count = (MAX_HELD / (MAX_PATH + HELD_EACH)) as u32 + 1;
    let mut shared = header(4, count);
    for i in 0..count {
        let mut e = entry_bytes(b"")[..62].to_vec();
        e[60..62].copy_from_slice(&0x0fffu16.to_be_bytes());
        e.push(0);
        if i == 0 {
            e.extend(vec![b'a'; MAX_PATH]);
        }
        e.push(0);
        shared.extend(e);
    }
    let index = split_by_hand(&repo, shared, &[]);
    let _ = by_hand(&repo, index);
    let error = submodules_of(&repo).unwrap_err();
    assert!(error.file.to_string_lossy().contains("sharedindex."), "{error}");
    assert!(error.why.contains("names take more than 128 MB"), "{error}");
    assert!(error.why.contains("git update-index --no-split-index"), "{error}");
}

/// In a SHA-256 repository git looks for the record at the size it has with a
/// SHA-1 hash, though it writes the longer one.
#[test]
fn an_end_record_is_checked_at_both_sizes() {
    let repo = Repo::new(Hash::Sha256);
    let mut entry = vec![0u8; 40];
    entry[24..28].copy_from_slice(&0o100644u32.to_be_bytes());
    entry.extend([7u8; 32]);
    entry.extend(1u16.to_be_bytes());
    entry.extend(b"a");
    entry.resize((74 + 1 + 8) & !7, 0);
    let entries = [header(2, 1), entry].concat();
    for hash_len in [20usize, 32] {
        let file = |offset: usize| {
            let record = extension(b"EOIE", &[&(offset as u32).to_be_bytes()[..], &vec![0; hash_len]].concat());
            let mut bytes = [entries.clone(), record].concat();
            let checksum = Sha256::digest(&bytes);
            bytes.extend_from_slice(&checksum);
            std::fs::write(repo.git_dir().join("index"), bytes).unwrap();
            repo.all()
        };
        assert_eq!(file(entries.len()).unwrap().len(), 1, "{hash_len}");
        assert!(file(12).is_err(), "{hash_len}");
    }
}
