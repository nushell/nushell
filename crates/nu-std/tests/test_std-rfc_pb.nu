use std-rfc/pb
use std/assert
use std/testing *

@test
def set_rejects_percentage_out_of_range [] {
    let low = try { pb set -1 } catch {|e| $e.msg }
    assert str contains $low "Invalid percentage"
    let high = try { pb set 101 } catch {|e| $e.msg }
    assert str contains $high "Invalid percentage"
}

@test
def set_idx_rejects_invalid_total_and_index [] {
    let zero_total = try { pb set-idx 0 0 } catch {|e| $e.msg }
    assert str contains $zero_total "Invalid total"
    let negative_total = try { pb set-idx 0 -1 } catch {|e| $e.msg }
    assert str contains $negative_total "Invalid total"
    let low_index = try { pb set-idx -1 10 } catch {|e| $e.msg }
    assert str contains $low_index "Invalid index"
    let high_index = try { pb set-idx 11 10 } catch {|e| $e.msg }
    assert str contains $high_index "Invalid index"
}
