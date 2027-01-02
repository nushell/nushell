use std/assert greater

# for examples
alias "random dice" = dice

# Generate a random dice roll
@search-terms "generate" "die" "1-6"
@example "Roll 1 dice with 6 sides each" { random dice }
@example "Roll 10 dice with 12 sides each" {
    random dice --dice 10 --sides 12
}
@example "Roll 5 reproducible dice with a seed" {
    random dice --dice 5 --seed 42
} --result [4 6 6 4 6]
export def dice [
    --dice = 1  # The amount of dice being rolled
    --sides = 6  # The amount of sides a die has
    --seed: int  # Seeds the RNG to get reproducible rolls
]: nothing -> list<int> {
    greater $dice 0 "The amount of dice must be greater than 0"
    greater $sides 1 "The amount of sides must be greater than 1"

    # each die takes its seed from 8 bytes of one stream, seeded or not
    random binary ($dice * 8) --seed $seed | chunks 8 | each { random int 1..$sides --seed ($in | into int --signed) }
}
