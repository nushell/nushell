#!/usr/bin/env bash
# Reproduce the offline design evidence from this directory or a frozen snapshot.
set -euo pipefail
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
export PYTHONDONTWRITEBYTECODE=1
default_suites=(argv_phase packs modes probe grammar registration lookups nested_routes facts vendor_helm scopes request
    native_engine gst_why_test generated_spec quote_lens domains workshop vendor)
if [[ $# == 0 ]]; then
    set -- "${default_suites[@]}"
fi
for suite in "$@"; do
    if [[ ! $suite =~ ^[a-z_]+$ || " ${default_suites[*]} " != *" $suite "* ]]; then
        printf 'Unknown completion check: %s\n' "$suite" >&2
        exit 2
    fi
done

run_suite() {
    case "$1" in
        domains) nu -n "$here/domains-check.nu" ;;
        workshop) python3 "$here/author.py" check-guide "$here/../completion-author-workshop.md" ;;
        vendor) python3 "$here/vendor.py" check ;;
        *) python3 "$here/$1.py" ;;
    esac
}

passed=0
failed=()
for suite in "$@"; do
    if run_suite "$suite"; then
        passed=$((passed + 1))
        printf 'PASS %s\n' "$suite"
    else
        status=$?
        failed+=("$suite")
        printf 'FAIL %s (exit %s)\n' "$suite" "$status" >&2
    fi
done
printf 'Completion suites: %s/%s passed\n' "$passed" "$#"
if [[ $passed != "$#" ]]; then
    printf 'Rerun failed suites: bash %q %s\n' "$0" "${failed[*]}" >&2
    exit 1
fi
