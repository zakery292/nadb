//! The tables of a level are opened together (`open_tables`).

use super::*;

fn row(i: u32) -> Rec {
    Rec { key: i.to_be_bytes().to_vec(), ver: 1, val: Some(vec![i as u8; 50]) }
}

#[test]
fn many_tables_open_in_order_and_the_first_bad_one_is_named() {
    let dir = std::env::temp_dir().join(format!("nadb-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // (Not in the order of their numbers, as after compactions.)
    let ids: Vec<u64> = (1..=60).map(|i| i * 37 % 61).collect();
    for (n, id) in ids.iter().enumerate() {
        write_table(&dir, *id, (0..20).map(|i| row(n as u32 * 100 + i))).unwrap().unwrap();
    }
    let still: Still = dir.as_path().into();
    for some in [0, 1, 2, 7, 60] {
        let open = open_tables(&still, &ids[..some]).unwrap();
        assert_eq!(open.iter().map(|t| t.id).collect::<Vec<_>>(), ids[..some]);
        for (n, t) in open.iter().enumerate() {
            assert_eq!(t.get(&row(n as u32 * 100 + 7).key, 1).unwrap().1, row(n as u32 * 100 + 7).val);
        }
    }
    // Two that cannot be opened, each in its own way: the first in the list counts.
    let file = |n: usize| dir.join(table_name(ids[n]));
    std::fs::remove_file(file(45)).unwrap();
    let mut b = std::fs::read(file(20)).unwrap();
    let end = b.len() - 100;
    b[end] ^= 1;
    std::fs::write(file(20), b).unwrap();
    for _ in 0..50 {
        assert_eq!(open_tables(&still, &ids).err().unwrap().kind(), io::ErrorKind::InvalidData);
        assert_eq!(open_tables(&still, &ids[21..]).err().unwrap().kind(), io::ErrorKind::NotFound);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
