#!/usr/bin/env bash
# Run the probe against libraries built from the greenfield worktree under test.
set -euo pipefail

if [[ $# != 1 ]]; then
    printf 'usage: bash %s PATH-TO-GREENFIELD\n' "$0" >&2
    exit 2
fi

here=$(cd -- "$(dirname -- "$0")" && pwd -P)
greenfield=$(cd -- "$1" && pwd -P)
cd -- "$greenfield"
target=${CARGO_TARGET_DIR:-target}

case $target in
    /*) ;;
    *) target="$greenfield/$target" ;;
esac

if [[ ${NU_COMPLETION_USE_PREBUILT:-0} == 1 ]]; then
    printf 'Using prebuilt Greenfield libraries at %s; this does not verify the source checkout.\n' "$target/debug" >&2
else
    if ! cargo build --locked -p nu-parser -p nu-protocol -p nu-engine -p nu-cmd-lang --features nu-engine/os; then
        printf 'Greenfield dependency build failed; no native bridge tests ran (%s).\n' "$greenfield" >&2
        exit 1
    fi
fi

for crate in nu_parser nu_protocol nu_engine nu_cmd_lang; do
    if [[ ! -r "$target/debug/lib$crate.rlib" ]]; then
        printf 'Missing Greenfield library: %s/debug/lib%s.rlib\n' "$target" "$crate" >&2
        exit 1
    fi
done

scratch=$(mktemp -d "${TMPDIR:-/tmp}/nu-completion.XXXXXXXX")
trap 'rm -f -- "$scratch/greenfield-tests" "$scratch/greenfield.rmeta" "$scratch/native.tsv" "$scratch/native-empty.tsv" "$scratch/signature.tsv" && rmdir -- "$scratch"' EXIT
output=(-o "$scratch/greenfield-tests")
if [[ ${NU_COMPLETION_TYPECHECK_ONLY:-0} == 1 ]]; then
    output=(--emit=metadata -o "$scratch/greenfield.rmeta")
    printf 'Type-checking the Greenfield probe without linking.\n' >&2
else
    printf 'Compiling and linking the Greenfield probe.\n' >&2
fi
"${RUSTC:-rustc}" --test --edition=2024 "$here/greenfield.rs" \
    -L "dependency=$target/debug/deps" \
    --extern "nu_parser=$target/debug/libnu_parser.rlib" \
    --extern "nu_protocol=$target/debug/libnu_protocol.rlib" \
    --extern "nu_engine=$target/debug/libnu_engine.rlib" \
    --extern "nu_cmd_lang=$target/debug/libnu_cmd_lang.rlib" \
    "${output[@]}"
if [[ ${NU_COMPLETION_TYPECHECK_ONLY:-0} == 1 ]]; then
    printf 'Greenfield probe type-checked; no tests ran.\n' >&2
    exit 0
fi
printf 'Exporting the parsed native signature and lowering the completion fixture.\n' >&2
NU_COMPLETION_SIGNATURE_EXPORT="$scratch/signature.tsv" "$scratch/greenfield-tests" --exact export_native_signature_inventory
PYTHONDONTWRITEBYTECODE=1 python3 "$here/author.py" lower-native-fixture "$here/native-publish.spec" "$scratch/signature.tsv" > "$scratch/native.tsv"
PYTHONDONTWRITEBYTECODE=1 python3 "$here/author.py" lower-native-fixture "$here/native-publish-empty.spec" "$scratch/signature.tsv" > "$scratch/native-empty.tsv"
printf 'Running the Greenfield probe tests.\n' >&2
NU_COMPLETION_NATIVE_FIXTURE="$scratch/native.tsv" NU_COMPLETION_NATIVE_EMPTY_FIXTURE="$scratch/native-empty.tsv" \
    "$scratch/greenfield-tests" --skip export_native_signature_inventory
