use super::super::contained_path::{pin_contained, pin_data_contained, pin_data_entry, pin_entry};
use super::swap_hook::before_next_use;
use super::*;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

struct Fixture {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    let (data, outside) = (top.join("data"), top.join("outside"));
    fs::create_dir_all(data.join("artifacts/a/b")).unwrap();
    fs::create_dir_all(outside.join("b")).unwrap();
    for dir in [
        data.join("artifacts/a/b"),
        outside.join("b"),
        outside.clone(),
    ] {
        fs::write(dir.join("note.md"), dir.to_str().unwrap()).unwrap();
    }
    Fixture {
        _tmp: tmp,
        data,
        outside,
    }
}

impl Fixture {
    fn pin(&self, rel: &str) -> PinnedPath {
        pin_data_contained(&self.data, rel).unwrap()
    }

    /// Replace `rel` with a link to `target` once `pinned` is checked.
    fn swap_before_use(&self, pinned: &PinnedPath, rel: &str, target: PathBuf) {
        let (link, aside) = (self.data.join(rel), self.data.join("aside"));
        before_next_use(pinned.real(), move || {
            fs::rename(&link, aside).unwrap();
            symlink(target, link).unwrap();
        });
    }

    fn assert_outside_untouched(&self) {
        for dir in [self.outside.join("b"), self.outside.clone()] {
            let text = fs::read_to_string(dir.join("note.md")).unwrap();
            assert_eq!(text, dir.to_str().unwrap(), "changed through the link");
        }
        let names = fs::read_dir(&self.outside).unwrap().count();
        assert_eq!(names, 2, "created or removed something through the link");
    }
}

fn swaps(f: &Fixture) -> [(&'static str, PathBuf); 3] {
    [
        ("artifacts/a/b/note.md", f.outside.join("note.md")),
        ("artifacts/a/b", f.outside.join("b")),
        ("artifacts/a", f.outside.clone()),
    ]
}

#[test]
fn a_link_swapped_in_after_the_check_stops_every_use() {
    type Use = fn(&PinnedPath) -> io::Result<()>;
    let uses: [(&str, Use); 4] = [
        ("read", |p| p.read().map(drop)),
        ("read_to_string", |p| p.read_to_string().map(drop)),
        ("write", |p| p.write("planted")),
        ("open_for_write", |p| p.open_for_write().map(drop)),
    ];
    for (name, use_it) in uses {
        for level in 0..3 {
            let f = fixture();
            let (rel, target) = swaps(&f)[level].clone();
            let pinned = f.pin("artifacts/a/b/note.md");
            f.swap_before_use(&pinned, rel, target);
            let err = use_it(&pinned).expect_err(&format!("{name} followed {rel}"));
            assert!(err.to_string().contains("symlink"), "{name} {rel}: {err}");
            f.assert_outside_untouched();
        }
    }
}

#[test]
fn creating_folders_never_follows_a_swapped_folder() {
    for level in 1..3 {
        let f = fixture();
        let (rel, target) = swaps(&f)[level].clone();
        let pinned = f.pin("artifacts/a/b/new/deep.md");
        let missing = f.data.join("artifacts/a/b/new");
        fs::create_dir(&missing).unwrap();
        f.swap_before_use(&pinned, rel, target);
        pinned.create_parent_dirs().unwrap_err();
        f.assert_outside_untouched();
    }
    let f = fixture();
    f.pin("artifacts/x/y/z").create_parent_dirs().unwrap();
    assert!(f.data.join("artifacts/x/y").is_dir());
    assert!(!f.data.join("artifacts/x/y/z").exists());
}

#[test]
fn an_entry_pin_deletes_a_link_that_leads_out() {
    let f = fixture();
    let link = f.data.join("artifacts/out");
    for remove in [PinnedPath::remove_file, PinnedPath::remove_all] {
        for pinned in [
            pin_data_entry(&f.data, "artifacts/out"),
            pin_entry(&f.data, "artifacts/out"),
        ] {
            symlink(&f.outside, &link).unwrap();
            let pinned = pinned.unwrap();
            pinned.read().unwrap_err();
            remove(&pinned).unwrap();
            assert!(fs::symlink_metadata(&link).is_err());
            f.assert_outside_untouched();
        }
    }
    symlink(&f.outside, &link).unwrap();
    assert!(pin_data_entry(&f.data, "artifacts/out/note.md").is_none());
    for rel in ["artifacts/", "artifacts/..", "artifacts/."] {
        assert!(pin_data_entry(&f.data, rel).is_none(), "{rel}");
    }
}

#[test]
fn a_delete_never_leaves_the_checked_folder() {
    for remove in [PinnedPath::remove_file, PinnedPath::remove_all] {
        for level in 1..3 {
            let f = fixture();
            let (rel, target) = swaps(&f)[level].clone();
            let pinned = f.pin("artifacts/a/b/note.md");
            f.swap_before_use(&pinned, rel, target);
            remove(&pinned).unwrap_err();
            f.assert_outside_untouched();
        }
    }
}

#[test]
fn a_folder_delete_removes_links_inside_it_and_never_their_targets() {
    let f = fixture();
    symlink(&f.outside, f.data.join("artifacts/a/dir-link")).unwrap();
    symlink(f.outside.join("note.md"), f.data.join("artifacts/a/b/link")).unwrap();
    f.pin("artifacts/a").remove_all().unwrap();
    assert!(!f.data.join("artifacts/a").exists());
    f.assert_outside_untouched();
}

#[test]
fn a_folder_swapped_for_a_link_loses_only_the_link() {
    let f = fixture();
    let pinned = f.pin("artifacts/a");
    f.swap_before_use(&pinned, "artifacts/a", f.outside.clone());
    pinned.remove_all().unwrap();
    f.assert_outside_untouched();
}

#[test]
fn deleting_a_link_inside_the_tree_keeps_its_target() {
    let f = fixture();
    symlink("a/b/note.md", f.data.join("artifacts/latest")).unwrap();
    f.pin("artifacts/latest").remove_file().unwrap();
    assert!(fs::symlink_metadata(f.data.join("artifacts/latest")).is_err());
    assert!(f.data.join("artifacts/a/b/note.md").exists());
}

#[test]
fn a_link_that_stays_in_its_tree_still_reads_and_writes() {
    let f = fixture();
    symlink("a/b/note.md", f.data.join("artifacts/latest")).unwrap();
    symlink("a/new.md", f.data.join("artifacts/next")).unwrap();
    f.pin("artifacts/latest").write("changed").unwrap();
    assert_eq!(f.pin("artifacts/latest").read().unwrap(), b"changed");
    f.pin("artifacts/next").write("made").unwrap();
    let made = fs::read_to_string(f.data.join("artifacts/a/new.md")).unwrap();
    assert_eq!(made, "made");
    let link = fs::symlink_metadata(f.data.join("artifacts/latest")).unwrap();
    assert!(link.file_type().is_symlink(), "the write replaced the link");
}

#[test]
fn a_data_folder_on_another_disk_still_works() {
    let f = fixture();
    let linked = f.outside.join("linked-data");
    symlink(&f.data, &linked).unwrap();
    let pinned = pin_data_contained(&linked, "artifacts/x/new.md").unwrap();
    pinned.write("hello").unwrap();
    assert_eq!(
        fs::read(f.data.join("artifacts/x/new.md")).unwrap(),
        b"hello"
    );
    assert_eq!(pinned.named(), linked.join("artifacts/x/new.md"));
}

#[test]
fn a_write_keeps_the_mode_and_creates_missing_folders() {
    let f = fixture();
    let note = f.data.join("artifacts/a/b/note.md");
    fs::set_permissions(&note, fs::Permissions::from_mode(0o750)).unwrap();
    f.pin("artifacts/a/b/note.md").write("x").unwrap();
    let mode = fs::metadata(&note).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o750);
    f.pin("artifacts/deep/er/new.md").write("x").unwrap();
    let (made, reference) = (f.data.join("artifacts/deep/er/new.md"), f.data.join("ref"));
    fs::write(&reference, "x").unwrap();
    assert_eq!(
        fs::metadata(made).unwrap().permissions().mode(),
        fs::metadata(reference).unwrap().permissions().mode()
    );
}

#[test]
fn a_folder_that_can_be_entered_but_not_listed_does_not_block_a_write() {
    let f = fixture();
    let a = f.data.join("artifacts/a");
    fs::set_permissions(&a, fs::Permissions::from_mode(0o111)).unwrap();
    let pinned = f.pin("artifacts/a/b/new.md");
    let written = pinned.write("x");
    let read = pinned.read();
    fs::set_permissions(&a, fs::Permissions::from_mode(0o755)).unwrap();
    written.unwrap();
    assert_eq!(read.unwrap(), b"x");
}

#[test]
fn a_fifo_is_refused_without_waiting() {
    let f = fixture();
    let fifo = f.data.join("artifacts/fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.unwrap().success());
    let pinned = f.pin("artifacts/fifo");
    pinned.read().unwrap_err();
    pinned.write("x").unwrap_err();
}

#[test]
fn a_missing_file_reads_as_not_found() {
    let f = fixture();
    for rel in ["artifacts/none.md", "artifacts/no/such/file.md"] {
        let err = f.pin(rel).read().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound, "{rel}");
    }
}

#[test]
fn a_tree_swapped_during_the_check_is_judged_by_where_it_led() {
    let f = fixture();
    let pinned = pin_contained(&f.data.join("artifacts"), "a/b/note.md").unwrap();
    assert_eq!(pinned.real(), f.data.join("artifacts/a/b/note.md"));
    fs::rename(f.data.join("artifacts"), f.data.join("aside")).unwrap();
    symlink(&f.outside, f.data.join("artifacts")).unwrap();
    pinned.write("planted").unwrap_err();
    assert!(pin_data_contained(&f.data, "artifacts/note.md").is_none());
    f.assert_outside_untouched();
}

#[test]
fn a_replaced_file_gets_its_mode_at_creation_and_exactly() {
    let f = fixture();
    let folder = PinnedPath::resolve(f.data.join("artifacts")).unwrap();
    let dir = folder.open_folder().unwrap();
    let mode_of = |file: &File| file.metadata().unwrap().permissions().mode() & 0o777;
    let private = create_new(dir.as_fd(), "private".as_ref(), Mode::from_raw_mode(0o600)).unwrap();
    assert_eq!(mode_of(&private), 0o600, "wider than asked at creation");

    for wanted in [0o600, 0o666] {
        let pinned = f.pin("artifacts/a/b/note.md");
        pinned.write_atomic_with_mode(b"new", wanted).unwrap();
        assert_eq!(mode_of(&pinned.open().unwrap()), wanted);
        assert_eq!(pinned.read().unwrap(), b"new");
    }
}

#[test]
fn replacing_a_child_replaces_a_link_and_never_its_target() {
    let f = fixture();
    symlink(f.outside.join("note.md"), f.data.join("artifacts/a/link")).unwrap();
    let child = f.pin("artifacts/a").child("link".as_ref()).unwrap();
    child.write_atomic(b"mine").unwrap();
    assert_eq!(child.read().unwrap(), b"mine");
    f.assert_outside_untouched();
}

#[test]
fn a_placed_link_replaces_a_file_or_a_link_and_never_its_target() {
    let f = fixture();
    let target = Path::new("/opt/tool");
    symlink(f.outside.join("note.md"), f.data.join("artifacts/a/link")).unwrap();
    for name in ["link", "b/note.md", "new/tool"] {
        let entry = pin_data_entry(&f.data, Path::new("artifacts/a").join(name)).unwrap();
        entry.place_symlink(target).unwrap();
        assert_eq!(fs::read_link(entry.real()).unwrap(), target, "{name}");
    }
    let folder = pin_data_entry(&f.data, "artifacts/a").unwrap();
    folder.place_symlink(target).unwrap_err();
    let names = fs::read_dir(f.data.join("artifacts")).unwrap().count();
    assert_eq!(names, 1, "a failed step left its temporary link");
    f.assert_outside_untouched();
}

#[test]
fn placing_never_follows_a_swapped_folder_or_name() {
    for (rel, target) in [("artifacts/a", "."), ("artifacts/a/b", "b")] {
        let f = fixture();
        let staged = PinnedPath::resolve(f.data.join("staged")).unwrap();
        fs::create_dir(staged.real()).unwrap();
        let entry = pin_data_entry(&f.data, "artifacts/a/b").unwrap();
        f.swap_before_use(&entry, rel, f.outside.join(target));
        entry.place_folder(&staged).unwrap_err();
        assert!(staged.real().is_dir());
        f.assert_outside_untouched();
    }
    let f = fixture();
    let entry = pin_data_entry(&f.data, "artifacts/a/new").unwrap();
    f.swap_before_use(&entry, "artifacts/a", f.outside.clone());
    entry.place_symlink(Path::new("/opt/tool")).unwrap_err();
    f.assert_outside_untouched();
}

#[test]
fn folders_are_made_and_dropped_without_following_a_link_or_losing_a_file() {
    let f = fixture();
    let made = pin_data_entry(&f.data, "artifacts/a/made").unwrap();
    made.create_folder().unwrap();
    made.create_folder().unwrap();
    fs::write(made.real().join("kept"), "kept").unwrap();
    made.remove_empty_folder().unwrap_err();
    fs::remove_file(made.real().join("kept")).unwrap();
    made.remove_empty_folder().unwrap();
    assert!(!made.real().exists());

    std::os::unix::fs::symlink(&f.outside, made.real()).unwrap();
    made.create_folder().unwrap_err();
    made.remove_empty_folder().unwrap_err();
    f.assert_outside_untouched();
}
