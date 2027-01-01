use nadb_sql::exec::Batch;

#[test]
fn a_large_batch_reserves_its_encoded_size() {
    let mut batch = Batch::default();
    for i in 0..20_000_u32 {
        let k = i.to_be_bytes().to_vec();
        if i % 3 == 0 {
            batch.del(k);
        } else {
            batch.put(k, vec![7; 257]);
        }
    }
    let bytes = batch.encode();
    assert_eq!(bytes.len(), batch.encoded_len());
    assert_eq!(Batch::decode(&bytes).unwrap().changes, batch.changes);
    assert_eq!(bytes.capacity(), bytes.len());
}
