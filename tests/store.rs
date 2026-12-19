//! The user's saved files.

use std::collections::BTreeSet;
use std::fs;

use movie_match::store::Store;

/// A store in a folder that doesn't exist yet, for one test.
fn store(name: &str) -> Store {
    let dir = std::env::temp_dir().join(format!(
        "movie-match-test-store-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    Store::new(dir)
}

#[test]
fn films_not_interested_in_survive_a_restart() {
    let store = store("not-interested");
    assert!(store.load_not_interested().expect("no file").is_empty());

    let films = BTreeSet::from([550, 841]);
    store.save_not_interested(&films).expect("save");
    let loaded = store.load_not_interested().expect("load");
    let _ = fs::remove_dir_all(store.dir());

    assert_eq!(loaded, films);
}

#[test]
fn a_file_that_cant_be_read_is_kept_aside_not_overwritten() {
    let store = store("bad-file");
    fs::create_dir_all(store.dir()).expect("create folder");
    fs::write(store.dir().join("not_interested.json"), "[550, 841").expect("write");

    let err = store.load_not_interested().expect_err("broken JSON");
    assert!(format!("{err:#}").contains("not_interested.json.bad"));
    store
        .save_not_interested(&BTreeSet::from([7]))
        .expect("save");
    let kept = fs::read_to_string(store.dir().join("not_interested.json.bad"));
    let loaded = store.load_not_interested().expect("load");
    let _ = fs::remove_dir_all(store.dir());

    assert_eq!(kept.expect("kept"), "[550, 841");
    assert_eq!(loaded, BTreeSet::from([7]));
}
