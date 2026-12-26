use std-rfc/pb
use std/assert
use std/testing *

@test
def set_rejects_percentage_out_of_range [] {
    assert error { pb set -1 }
    assert error { pb set 101 }
}

@test
def set_idx_rejects_invalid_total_and_index [] {
    assert error { pb set-idx 0 0 }
    assert error { pb set-idx 0 -1 }
    assert error { pb set-idx -1 10 }
    assert error { pb set-idx 11 10 }
}