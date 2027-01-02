#!/usr/bin/env nu

# Write the nightly.json that ./flake.nix builds from: the tag of a nightly
# release and, per Nix system, the URL and hash of its archive.
#
# Meant to run in the nightly workflow once the release assets are uploaded.
# Reads GITHUB_TOKEN from the environment when it is set, to stay clear of the
# rate limit for anonymous API requests.

# Nix system to the Rust target of the archive it gets. Linux takes the glibc
# builds, which package.nix patches to run from the Nix store.
#
# Only the major systems for now. The release also has archives for
# armv7l-linux, riscv64-linux and loongarch64-linux; adding one is a line here.
# Not x86_64-darwin: nixpkgs dropped it in 26.11.
const TARGETS = {
    x86_64-linux: x86_64-unknown-linux-gnu
    aarch64-linux: aarch64-unknown-linux-gnu
    aarch64-darwin: aarch64-apple-darwin
}

# Generate nightly.json for a nightly release.
def main [
    --tag: string # Release tag, e.g. 0.117.1-nightly.5+4e65e63 (default: the latest nightly)
] {
    let out = $env.FILE_PWD | path join nightly.json
    let headers = match $env.GITHUB_TOKEN? {
        null | '' => []
        $token => [Authorization $'Bearer ($token)']
    }

    # Listed and filtered instead of fetched by tag: the tags contain a `+`,
    # and only a handful of nightlies exist at a time.
    let releases = http get --headers $headers https://api.github.com/repos/nushell/nightly/releases
        | where tag_name =~ nightly
        | sort-by --reverse created_at
    let release = if $tag == null { $releases | get 0? } else {
        $releases | where tag_name == $tag | get 0?
    }
    if $release == null {
        error make { msg: $'no nightly release ($tag | default "at all") in nushell/nightly' }
    }

    let systems = $TARGETS
        | transpose system target
        | each {|entry|
            let archive = $'($entry.target).tar.gz'
            let asset = $release.assets | where name ends-with $archive | get 0?
            if $asset == null {
                error make { msg: $'release ($release.tag_name) has no archive for ($entry.target)' }
            }
            [$entry.system { url: $asset.browser_download_url, hash: $asset.digest }]
        }
        | into record

    {
        tag: $release.tag_name
        # The tag without the commit, which is what `version` reports.
        version: ($release.tag_name | split row '+' | first)
        systems: $systems
    } | to json | $in + "\n" | save --force $out

    print $'wrote ($out) for ($release.tag_name): ($systems | columns | str join ", ")'
}
