use std/assert
use std/testing *
use std-rfc/random

@test
def random_choice_return_type_depending_on_n [] {
    let no_n = [a b c] | random choice | describe
    assert equal $no_n "string"

    let with_n = [a b c] | random choice 1 | describe
    assert equal $with_n "list<string>"
}

@test
def random_choice_zero_elements [] {
    assert equal ([a b c] | random choice 0) []
    assert equal ([] | random choice 0) []
}

@test
def random_choice_negative_n_errors [] {
    try {
        [a b c] | random choice -1
        assert false
    } catch {|err|
        assert ($err.msg has "negative number of elements")
    }
}
