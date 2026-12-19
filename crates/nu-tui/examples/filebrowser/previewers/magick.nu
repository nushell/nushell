# Previewer for the image formats the built-in pane cannot decode (HEIC/HEIF,
# AVIF, JPEG XL), for crates/nu-tui/examples/filebrowser/filebrowser.nu:
# ImageMagick converts them to a PNG on stdout, no larger than
# `$env.file-browser.preview.raster_px` either way. No keys of its own: the
# built-in zoom and pan apply.

$env.file-browser.preview.plugins ++= [{
    name: magick
    # Without ImageMagick the built-in pane takes over. `.hif`, the HEIF of
    # Fujifilm and Canon cameras, has no MIME type in `ls --mime-type`.
    handles: {|file|
        ($file.mime in [image/heic image/heif image/avif image/jxl] or $file.ext == hif) and (which magick | is-not-empty)
    }
    render: {|file, ctx|
        let px = $env.file-browser.preview.raster_px
        # `filename:literal` keeps a name like `a[1].heic` from being read as
        # a frame selector; level 1 is the quickest PNG, and it goes nowhere
        # but this pane.
        (magick -define filename:literal=true $file.path -auto-orient
            -thumbnail $"($px)x($px)>" -define png:compression-level=1 png:-)
        | complete
        | if $in.exit_code == 0 { $in.stdout } else { $"\(magick failed\)\n($in.stderr)" }
    }
}]
