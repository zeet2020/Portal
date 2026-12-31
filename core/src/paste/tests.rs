use super::*;

fn arrived(entries: &[(&str, Option<u64>)]) -> io::Result<Copied> {
    let entries =
        entries.iter().map(|&(path, size)| Listed { path: path.into(), size, modified: 0 }).collect();
    let list = List { port: 1, key: "k".into(), ticket: "t".into(), entries };
    Copied::new("[::ffff:192.168.1.5]:9".parse().unwrap(), list)
}

#[test]
fn a_list_becomes_folders_and_files() {
    let copied = arrived(&[
        ("a?b.txt", Some(1)),
        ("trip", None),
        ("a*b.txt", Some(2)),
        ("trip/x", Some(3)),
        ("trip/X", Some(4)),
    ])
    .unwrap();
    let paths: Vec<_> = (1..copied.nodes.len()).map(|id| copied.path(id).join("/")).collect();
    // Cleaned names, and none the same where upper and lower case are.
    assert_eq!(paths, ["a_b.txt", "trip", "a_b (1).txt", "trip/x", "trip/X (1)"]);
    let numbers: Vec<_> = copied.nodes[1..].iter().map(|node| node.number).collect();
    assert_eq!(numbers, [0, 1, 2, 3, 4], "it would read the wrong file");
    assert_eq!((copied.files, copied.list.host.as_str()), (4, "192.168.1.5"));
}

/// Each file may only cost so much, however many there are beside it.
#[test]
fn a_huge_folder_is_no_slower_per_file() {
    let start = std::time::Instant::now();
    let copied = arrived(&vec![("a.txt", Some(1)); 20_000]).unwrap();
    assert_eq!(copied.nodes[20_000].name, "a (19999).txt");
    #[cfg(target_os = "linux")]
    {
        assert!((1..=20_000).all(|id| copied.child(0, &copied.nodes[id].name) == Some(id)));
        assert_eq!(copied.child(0, "A.txt"), None, "names here differ by case");
    }
    assert!(start.elapsed() < Duration::from_secs(10), "took {:?}", start.elapsed());
}

#[test]
fn a_list_that_leads_elsewhere_is_refused() {
    for entries in [
        &[("../evil", Some(1))][..],
        &[("/etc/passwd", Some(1))],
        &[("nowhere/a", Some(1))],
        &[("a", Some(1)), ("a/b", Some(1))],
        &[("a", None), ("a/..", None)],
        &[("a", None), ("a", None)],
        &[("", Some(1))],
        &[("..", None)],
    ] {
        assert!(arrived(entries).is_err(), "{entries:?} was accepted");
    }
}

#[test]
fn only_what_was_copied_can_be_read_and_only_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let file = dir.path().join("a");
    std::fs::write(&file, "0123456789").unwrap();
    let shelf = Shelf::new(&[file.clone(), dir.path().join("folder")]).unwrap();
    let mut last = None;
    assert_eq!(shelf.piece(&mut last, 0, 2, 3).unwrap(), b"234");
    assert_eq!(shelf.piece(&mut last, 0, 8, 100).unwrap(), b"89");
    assert_eq!(shelf.piece(&mut last, 0, 99, 100).unwrap(), b"");
    assert!(shelf.piece(&mut last, 0, u64::MAX, 100).is_err());
    assert!(shelf.piece(&mut last, 1, 0, 1).is_err(), "read a folder");
    assert!(shelf.piece(&mut last, 2, 0, 1).is_err(), "read past the list");
    std::fs::write(&file, "9876543210!").unwrap();
    assert!(shelf.piece(&mut last, 0, 0, 1).is_err(), "read a file that was changed");
}
