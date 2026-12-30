DROP TABLE IF EXISTS sync_mutations, sync_device_sequences, sync_changes, sync_batches_v2, sync_snapshot_items, sync_snapshots;
ALTER TABLE sync_entities DROP COLUMN IF EXISTS seqs;
ALTER TABLE server_state DROP COLUMN IF EXISTS sync_v2_retired;
