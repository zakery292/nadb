//! Several nodes started at one moment under a new common folder: each must get its own
//! (GitHub's first run beside MySQL: two of three gave up with "File exists").
use nadb_store::disk::create_dir_all;
use std::sync::Barrier;

#[test]
fn many_make_the_same_folder_at_once() {
    let root = std::env::temp_dir().join(format!("nadb-same-folder-{}", std::process::id()));
    for round in 0..300 {
        let (up, start) = (root.join(round.to_string()), Barrier::new(8));
        std::thread::scope(|s| {
            for i in 0..8 {
                let (up, start) = (&up, &start);
                s.spawn(move || {
                    start.wait();
                    create_dir_all(&up.join("data").join(i.to_string())).unwrap_or_else(|e| panic!("round {round}, node {i}: {e}"));
                });
            }
        });
    }
    // A file in the way is still an error.
    std::fs::write(root.join("file"), "x").unwrap();
    assert!(create_dir_all(&root.join("file").join("0")).is_err());
    assert!(create_dir_all(&root.join("file")).is_err());
    std::fs::remove_dir_all(&root).unwrap();
}
