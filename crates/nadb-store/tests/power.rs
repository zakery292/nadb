//! Power cuts, kills and disk errors under the storage engine (docs/00, T4):
//! random work, a cut at a random change, reopen, compare with a plain model.
//! `NADB_POWER_SEEDS=100..200` runs other seeds; scripts/power.sh runs many.

const WIDE: bool = false;
include!("common/power_work.rs");

const ROWS: &[u8] = &[];
fn narrow_reads_the_same(_: &Store) -> Result<(), String> {
    Ok(())
}
fn beside(_: &[Op], _: &mut SmallRng) -> Vec<usize> {
    Vec::new()
}

#[test]
fn power_cut_store() {
    run("store", &[0, 71, 2], 200, false);
}

#[test]
fn disk_errors_store() {
    run("store-errors", &[], 150, true);
}
