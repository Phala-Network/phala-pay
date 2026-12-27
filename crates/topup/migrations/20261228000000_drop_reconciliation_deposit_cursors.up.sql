-- Nothing reads or writes this table: the reconciler keeps its position in
-- reconciliation_work_cursors. v0.16.0 (N-1) does not touch it either, so it runs unchanged.
DROP TABLE reconciliation_deposit_cursors;
