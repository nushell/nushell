use nu_ansi_term::*;
use nu_engine::command_prelude::*;
use nu_protocol::Parameter;
use nu_protocol::{Signals, engine::StateWorkingSet, shell_error::generic::GenericError};
use std::collections::HashMap;
use std::sync::LazyLock;

#[derive(Clone)]
pub struct Ansi;

struct AnsiCode {
    short_name: Option<&'static str>,
    long_name: &'static str,
    code: &'static str,
}

// Store static escape-sequence literals directly instead of building them at
// runtime via `LazyLock<Vec<AnsiCode>>` and `nu_ansi_term` calls. That keeps
// the table in static data with no large initializer closure in `.text` (see
// #9711) and avoids allocating a `String` for each of the 440 entries on the
// first `ansi` call, while preserving the order used by `ansi --list` and the
// 409-item preview cutoff.
#[rustfmt::skip]
static CODE_LIST: &[AnsiCode] = &[
    AnsiCode{ short_name: Some("g"), long_name: "green", code: "\x1b[32m"},
    AnsiCode{ short_name: Some("gb"), long_name: "green_bold", code: "\x1b[1;32m"},
    AnsiCode{ short_name: Some("gu"), long_name: "green_underline", code: "\x1b[4;32m"},
    AnsiCode{ short_name: Some("gi"), long_name: "green_italic", code: "\x1b[3;32m"},
    AnsiCode{ short_name: Some("gd"), long_name: "green_dimmed", code: "\x1b[2;32m"},
    AnsiCode{ short_name: Some("gr"), long_name: "green_reverse", code: "\x1b[7;32m"},
    AnsiCode{ short_name: Some("bg_g"), long_name: "bg_green", code: "\x1b[42m"},

    AnsiCode{ short_name: Some("lg"), long_name: "light_green", code: "\x1b[92m"},
    AnsiCode{ short_name: Some("lgb"), long_name: "light_green_bold", code: "\x1b[1;92m"},
    AnsiCode{ short_name: Some("lgu"), long_name: "light_green_underline", code: "\x1b[4;92m"},
    AnsiCode{ short_name: Some("lgi"), long_name: "light_green_italic", code: "\x1b[3;92m"},
    AnsiCode{ short_name: Some("lgd"), long_name: "light_green_dimmed", code: "\x1b[2;92m"},
    AnsiCode{ short_name: Some("lgr"), long_name: "light_green_reverse", code: "\x1b[7;92m"},
    AnsiCode{ short_name: Some("bg_lg"), long_name: "bg_light_green", code: "\x1b[102m"},

    AnsiCode{ short_name: Some("r"), long_name: "red", code: "\x1b[31m"},
    AnsiCode{ short_name: Some("rb"), long_name: "red_bold", code: "\x1b[1;31m"},
    AnsiCode{ short_name: Some("ru"), long_name: "red_underline", code: "\x1b[4;31m"},
    AnsiCode{ short_name: Some("ri"), long_name: "red_italic", code: "\x1b[3;31m"},
    AnsiCode{ short_name: Some("rd"), long_name: "red_dimmed", code: "\x1b[2;31m"},
    AnsiCode{ short_name: Some("rr"), long_name: "red_reverse", code: "\x1b[7;31m"},
    AnsiCode{ short_name: Some("bg_r"), long_name: "bg_red", code: "\x1b[41m"},

    AnsiCode{ short_name: Some("lr"), long_name: "light_red", code: "\x1b[91m"},
    AnsiCode{ short_name: Some("lrb"), long_name: "light_red_bold", code: "\x1b[1;91m"},
    AnsiCode{ short_name: Some("lru"), long_name: "light_red_underline", code: "\x1b[4;91m"},
    AnsiCode{ short_name: Some("lri"), long_name: "light_red_italic", code: "\x1b[3;91m"},
    AnsiCode{ short_name: Some("lrd"), long_name: "light_red_dimmed", code: "\x1b[2;91m"},
    AnsiCode{ short_name: Some("lrr"), long_name: "light_red_reverse", code: "\x1b[7;91m"},
    AnsiCode{ short_name: Some("bg_lr"), long_name: "bg_light_red", code: "\x1b[101m"},

    AnsiCode{ short_name: Some("b"), long_name: "blue", code: "\x1b[34m"},
    AnsiCode{ short_name: Some("bb"), long_name: "blue_bold", code: "\x1b[1;34m"},
    AnsiCode{ short_name: Some("bu"), long_name: "blue_underline", code: "\x1b[4;34m"},
    AnsiCode{ short_name: Some("bi"), long_name: "blue_italic", code: "\x1b[3;34m"},
    AnsiCode{ short_name: Some("bd"), long_name: "blue_dimmed", code: "\x1b[2;34m"},
    AnsiCode{ short_name: Some("br"), long_name: "blue_reverse", code: "\x1b[7;34m"},
    AnsiCode{ short_name: Some("bg_b"), long_name: "bg_blue", code: "\x1b[44m"},

    AnsiCode{ short_name: Some("lu"), long_name: "light_blue", code: "\x1b[94m"},
    AnsiCode{ short_name: Some("lub"), long_name: "light_blue_bold", code: "\x1b[1;94m"},
    AnsiCode{ short_name: Some("luu"), long_name: "light_blue_underline", code: "\x1b[4;94m"},
    AnsiCode{ short_name: Some("lui"), long_name: "light_blue_italic", code: "\x1b[3;94m"},
    AnsiCode{ short_name: Some("lud"), long_name: "light_blue_dimmed", code: "\x1b[2;94m"},
    AnsiCode{ short_name: Some("lur"), long_name: "light_blue_reverse", code: "\x1b[7;94m"},
    AnsiCode{ short_name: Some("bg_lu"), long_name: "bg_light_blue", code: "\x1b[104m"},

    AnsiCode{ short_name: Some("k"), long_name: "black", code: "\x1b[30m"},
    AnsiCode{ short_name: Some("kb"), long_name: "black_bold", code: "\x1b[1;30m"},
    AnsiCode{ short_name: Some("ku"), long_name: "black_underline", code: "\x1b[4;30m"},
    AnsiCode{ short_name: Some("ki"), long_name: "black_italic", code: "\x1b[3;30m"},
    AnsiCode{ short_name: Some("kd"), long_name: "black_dimmed", code: "\x1b[2;30m"},
    AnsiCode{ short_name: Some("kr"), long_name: "black_reverse", code: "\x1b[7;30m"},
    AnsiCode{ short_name: Some("bg_k"), long_name: "bg_black", code: "\x1b[40m"},

    AnsiCode{ short_name: Some("ligr"), long_name: "light_gray", code: "\x1b[97m"},
    AnsiCode{ short_name: Some("ligrb"), long_name: "light_gray_bold", code: "\x1b[1;97m"},
    AnsiCode{ short_name: Some("ligru"), long_name: "light_gray_underline", code: "\x1b[4;97m"},
    AnsiCode{ short_name: Some("ligri"), long_name: "light_gray_italic", code: "\x1b[3;97m"},
    AnsiCode{ short_name: Some("ligrd"), long_name: "light_gray_dimmed", code: "\x1b[2;97m"},
    AnsiCode{ short_name: Some("ligrr"), long_name: "light_gray_reverse", code: "\x1b[7;97m"},
    AnsiCode{ short_name: Some("bg_ligr"), long_name: "bg_light_gray", code: "\x1b[107m"},

    AnsiCode{ short_name: Some("y"), long_name: "yellow", code: "\x1b[33m"},
    AnsiCode{ short_name: Some("yb"), long_name: "yellow_bold", code: "\x1b[1;33m"},
    AnsiCode{ short_name: Some("yu"), long_name: "yellow_underline", code: "\x1b[4;33m"},
    AnsiCode{ short_name: Some("yi"), long_name: "yellow_italic", code: "\x1b[3;33m"},
    AnsiCode{ short_name: Some("yd"), long_name: "yellow_dimmed", code: "\x1b[2;33m"},
    AnsiCode{ short_name: Some("yr"), long_name: "yellow_reverse", code: "\x1b[7;33m"},
    AnsiCode{ short_name: Some("bg_y"), long_name: "bg_yellow", code: "\x1b[43m"},

    AnsiCode{ short_name: Some("ly"), long_name: "light_yellow", code: "\x1b[93m"},
    AnsiCode{ short_name: Some("lyb"), long_name: "light_yellow_bold", code: "\x1b[1;93m"},
    AnsiCode{ short_name: Some("lyu"), long_name: "light_yellow_underline", code: "\x1b[4;93m"},
    AnsiCode{ short_name: Some("lyi"), long_name: "light_yellow_italic", code: "\x1b[3;93m"},
    AnsiCode{ short_name: Some("lyd"), long_name: "light_yellow_dimmed", code: "\x1b[2;93m"},
    AnsiCode{ short_name: Some("lyr"), long_name: "light_yellow_reverse", code: "\x1b[7;93m"},
    AnsiCode{ short_name: Some("bg_ly"), long_name: "bg_light_yellow", code: "\x1b[103m"},

    AnsiCode{ short_name: Some("p"), long_name: "purple", code: "\x1b[35m"},
    AnsiCode{ short_name: Some("pb"), long_name: "purple_bold", code: "\x1b[1;35m"},
    AnsiCode{ short_name: Some("pu"), long_name: "purple_underline", code: "\x1b[4;35m"},
    AnsiCode{ short_name: Some("pi"), long_name: "purple_italic", code: "\x1b[3;35m"},
    AnsiCode{ short_name: Some("pd"), long_name: "purple_dimmed", code: "\x1b[2;35m"},
    AnsiCode{ short_name: Some("pr"), long_name: "purple_reverse", code: "\x1b[7;35m"},
    AnsiCode{ short_name: Some("bg_p"), long_name: "bg_purple", code: "\x1b[45m"},

    AnsiCode{ short_name: Some("lp"), long_name: "light_purple", code: "\x1b[95m"},
    AnsiCode{ short_name: Some("lpb"), long_name: "light_purple_bold", code: "\x1b[1;95m"},
    AnsiCode{ short_name: Some("lpu"), long_name: "light_purple_underline", code: "\x1b[4;95m"},
    AnsiCode{ short_name: Some("lpi"), long_name: "light_purple_italic", code: "\x1b[3;95m"},
    AnsiCode{ short_name: Some("lpd"), long_name: "light_purple_dimmed", code: "\x1b[2;95m"},
    AnsiCode{ short_name: Some("lpr"), long_name: "light_purple_reverse", code: "\x1b[7;95m"},
    AnsiCode{ short_name: Some("bg_lp"), long_name: "bg_light_purple", code: "\x1b[105m"},

    AnsiCode{ short_name: Some("m"), long_name: "magenta", code: "\x1b[35m"},
    AnsiCode{ short_name: Some("mb"), long_name: "magenta_bold", code: "\x1b[1;35m"},
    AnsiCode{ short_name: Some("mu"), long_name: "magenta_underline", code: "\x1b[4;35m"},
    AnsiCode{ short_name: Some("mi"), long_name: "magenta_italic", code: "\x1b[3;35m"},
    AnsiCode{ short_name: Some("md"), long_name: "magenta_dimmed", code: "\x1b[2;35m"},
    AnsiCode{ short_name: Some("mr"), long_name: "magenta_reverse", code: "\x1b[7;35m"},
    AnsiCode{ short_name: Some("bg_m"), long_name: "bg_magenta", code: "\x1b[45m"},

    AnsiCode{ short_name: Some("lm"), long_name: "light_magenta", code: "\x1b[95m"},
    AnsiCode{ short_name: Some("lmb"), long_name: "light_magenta_bold", code: "\x1b[1;95m"},
    AnsiCode{ short_name: Some("lmu"), long_name: "light_magenta_underline", code: "\x1b[4;95m"},
    AnsiCode{ short_name: Some("lmi"), long_name: "light_magenta_italic", code: "\x1b[3;95m"},
    AnsiCode{ short_name: Some("lmd"), long_name: "light_magenta_dimmed", code: "\x1b[2;95m"},
    AnsiCode{ short_name: Some("lmr"), long_name: "light_magenta_reverse", code: "\x1b[7;95m"},
    AnsiCode{ short_name: Some("bg_lm"), long_name: "bg_light_magenta", code: "\x1b[105m"},

    AnsiCode{ short_name: Some("c"), long_name: "cyan", code: "\x1b[36m"},
    AnsiCode{ short_name: Some("cb"), long_name: "cyan_bold", code: "\x1b[1;36m"},
    AnsiCode{ short_name: Some("cu"), long_name: "cyan_underline", code: "\x1b[4;36m"},
    AnsiCode{ short_name: Some("ci"), long_name: "cyan_italic", code: "\x1b[3;36m"},
    AnsiCode{ short_name: Some("cd"), long_name: "cyan_dimmed", code: "\x1b[2;36m"},
    AnsiCode{ short_name: Some("cr"), long_name: "cyan_reverse", code: "\x1b[7;36m"},
    AnsiCode{ short_name: Some("bg_c"), long_name: "bg_cyan", code: "\x1b[46m"},

    AnsiCode{ short_name: Some("lc"), long_name: "light_cyan", code: "\x1b[96m"},
    AnsiCode{ short_name: Some("lcb"), long_name: "light_cyan_bold", code: "\x1b[1;96m"},
    AnsiCode{ short_name: Some("lcu"), long_name: "light_cyan_underline", code: "\x1b[4;96m"},
    AnsiCode{ short_name: Some("lci"), long_name: "light_cyan_italic", code: "\x1b[3;96m"},
    AnsiCode{ short_name: Some("lcd"), long_name: "light_cyan_dimmed", code: "\x1b[2;96m"},
    AnsiCode{ short_name: Some("lcr"), long_name: "light_cyan_reverse", code: "\x1b[7;96m"},
    AnsiCode{ short_name: Some("bg_lc"), long_name: "bg_light_cyan", code: "\x1b[106m"},

    AnsiCode{ short_name: Some("w"), long_name: "white", code: "\x1b[37m"},
    AnsiCode{ short_name: Some("wb"), long_name: "white_bold", code: "\x1b[1;37m"},
    AnsiCode{ short_name: Some("wu"), long_name: "white_underline", code: "\x1b[4;37m"},
    AnsiCode{ short_name: Some("wi"), long_name: "white_italic", code: "\x1b[3;37m"},
    AnsiCode{ short_name: Some("wd"), long_name: "white_dimmed", code: "\x1b[2;37m"},
    AnsiCode{ short_name: Some("wr"), long_name: "white_reverse", code: "\x1b[7;37m"},
    AnsiCode{ short_name: Some("bg_w"), long_name: "bg_white", code: "\x1b[47m"},

    AnsiCode{ short_name: Some("dgr"), long_name: "dark_gray", code: "\x1b[90m"},
    AnsiCode{ short_name: Some("dgrb"), long_name: "dark_gray_bold", code: "\x1b[1;90m"},
    AnsiCode{ short_name: Some("dgru"), long_name: "dark_gray_underline", code: "\x1b[4;90m"},
    AnsiCode{ short_name: Some("dgri"), long_name: "dark_gray_italic", code: "\x1b[3;90m"},
    AnsiCode{ short_name: Some("dgrd"), long_name: "dark_gray_dimmed", code: "\x1b[2;90m"},
    AnsiCode{ short_name: Some("dgrr"), long_name: "dark_gray_reverse", code: "\x1b[7;90m"},
    AnsiCode{ short_name: Some("bg_dgr"), long_name: "bg_dark_gray", code: "\x1b[100m"},

    AnsiCode{ short_name: Some("def"), long_name: "default", code: "\x1b[39m"},
    AnsiCode{ short_name: Some("defb"), long_name: "default_bold", code: "\x1b[1;39m"},
    AnsiCode{ short_name: Some("defu"), long_name: "default_underline", code: "\x1b[4;39m"},
    AnsiCode{ short_name: Some("defi"), long_name: "default_italic", code: "\x1b[3;39m"},
    AnsiCode{ short_name: Some("defd"), long_name: "default_dimmed", code: "\x1b[2;39m"},
    AnsiCode{ short_name: Some("defr"), long_name: "default_reverse", code: "\x1b[7;39m"},
    AnsiCode{ short_name: Some("bg_def"), long_name: "bg_default", code: "\x1b[49m"},

    // Xterm 256 colors with conflicting names names preceded by x
    AnsiCode { short_name: Some("xblack"), long_name: "xterm_black", code: "\x1b[38;5;0m"},
    AnsiCode { short_name: Some("maroon"), long_name: "xterm_maroon", code: "\x1b[38;5;1m"},
    AnsiCode { short_name: Some("xgreen"), long_name: "xterm_green", code: "\x1b[38;5;2m"},
    AnsiCode { short_name: Some("olive"), long_name: "xterm_olive", code: "\x1b[38;5;3m"},
    AnsiCode { short_name: Some("navy"), long_name: "xterm_navy", code: "\x1b[38;5;4m"},
    AnsiCode { short_name: Some("xpurplea"), long_name: "xterm_purplea", code: "\x1b[38;5;5m"},
    AnsiCode { short_name: Some("teal"), long_name: "xterm_teal", code: "\x1b[38;5;6m"},
    AnsiCode { short_name: Some("silver"), long_name: "xterm_silver", code: "\x1b[38;5;7m"},
    AnsiCode { short_name: Some("grey"), long_name: "xterm_grey", code: "\x1b[38;5;8m"},
    AnsiCode { short_name: Some("xred"), long_name: "xterm_red", code: "\x1b[38;5;9m"},
    AnsiCode { short_name: Some("lime"), long_name: "xterm_lime", code: "\x1b[38;5;10m"},
    AnsiCode { short_name: Some("xyellow"), long_name: "xterm_yellow", code: "\x1b[38;5;11m"},
    AnsiCode { short_name: Some("xblue"), long_name: "xterm_blue", code: "\x1b[38;5;12m"},
    AnsiCode { short_name: Some("fuchsia"), long_name: "xterm_fuchsia", code: "\x1b[38;5;13m"},
    AnsiCode { short_name: Some("aqua"), long_name: "xterm_aqua", code: "\x1b[38;5;14m"},
    AnsiCode { short_name: Some("xwhite"), long_name: "xterm_white", code: "\x1b[38;5;15m"},
    AnsiCode { short_name: Some("grey0"), long_name: "xterm_grey0", code: "\x1b[38;5;16m"},
    AnsiCode { short_name: Some("navyblue"), long_name: "xterm_navyblue", code: "\x1b[38;5;17m"},
    AnsiCode { short_name: Some("darkblue"), long_name: "xterm_darkblue", code: "\x1b[38;5;18m"},
    AnsiCode { short_name: Some("blue3a"), long_name: "xterm_blue3a", code: "\x1b[38;5;19m"},
    AnsiCode { short_name: Some("blue3b"), long_name: "xterm_blue3b", code: "\x1b[38;5;20m"},
    AnsiCode { short_name: Some("blue1"), long_name: "xterm_blue1", code: "\x1b[38;5;21m"},
    AnsiCode { short_name: Some("darkgreen"), long_name: "xterm_darkgreen", code: "\x1b[38;5;22m"},
    AnsiCode { short_name: Some("deepskyblue4a"), long_name: "xterm_deepskyblue4a", code: "\x1b[38;5;23m"},
    AnsiCode { short_name: Some("deepskyblue4b"), long_name: "xterm_deepskyblue4b", code: "\x1b[38;5;24m"},
    AnsiCode { short_name: Some("deepskyblue4c"), long_name: "xterm_deepskyblue4c", code: "\x1b[38;5;25m"},
    AnsiCode { short_name: Some("dodgerblue3"), long_name: "xterm_dodgerblue3", code: "\x1b[38;5;26m"},
    AnsiCode { short_name: Some("dodgerblue2"), long_name: "xterm_dodgerblue2", code: "\x1b[38;5;27m"},
    AnsiCode { short_name: Some("green4"), long_name: "xterm_green4", code: "\x1b[38;5;28m"},
    AnsiCode { short_name: Some("springgreen4"), long_name: "xterm_springgreen4", code: "\x1b[38;5;29m"},
    AnsiCode { short_name: Some("turquoise4"), long_name: "xterm_turquoise4", code: "\x1b[38;5;30m"},
    AnsiCode { short_name: Some("deepskyblue3a"), long_name: "xterm_deepskyblue3a", code: "\x1b[38;5;31m"},
    AnsiCode { short_name: Some("deepskyblue3b"), long_name: "xterm_deepskyblue3b", code: "\x1b[38;5;32m"},
    AnsiCode { short_name: Some("dodgerblue1"), long_name: "xterm_dodgerblue1", code: "\x1b[38;5;33m"},
    AnsiCode { short_name: Some("green3a"), long_name: "xterm_green3a", code: "\x1b[38;5;34m"},
    AnsiCode { short_name: Some("springgreen3a"), long_name: "xterm_springgreen3a", code: "\x1b[38;5;35m"},
    AnsiCode { short_name: Some("darkcyan"), long_name: "xterm_darkcyan", code: "\x1b[38;5;36m"},
    AnsiCode { short_name: Some("lightseagreen"), long_name: "xterm_lightseagreen", code: "\x1b[38;5;37m"},
    AnsiCode { short_name: Some("deepskyblue2"), long_name: "xterm_deepskyblue2", code: "\x1b[38;5;38m"},
    AnsiCode { short_name: Some("deepskyblue1"), long_name: "xterm_deepskyblue1", code: "\x1b[38;5;39m"},
    AnsiCode { short_name: Some("green3b"), long_name: "xterm_green3b", code: "\x1b[38;5;40m"},
    AnsiCode { short_name: Some("springgreen3b"), long_name: "xterm_springgreen3b", code: "\x1b[38;5;41m"},
    AnsiCode { short_name: Some("springgreen2a"), long_name: "xterm_springgreen2a", code: "\x1b[38;5;42m"},
    AnsiCode { short_name: Some("cyan3"), long_name: "xterm_cyan3", code: "\x1b[38;5;43m"},
    AnsiCode { short_name: Some("darkturquoise"), long_name: "xterm_darkturquoise", code: "\x1b[38;5;44m"},
    AnsiCode { short_name: Some("turquoise2"), long_name: "xterm_turquoise2", code: "\x1b[38;5;45m"},
    AnsiCode { short_name: Some("green1"), long_name: "xterm_green1", code: "\x1b[38;5;46m"},
    AnsiCode { short_name: Some("springgreen2b"), long_name: "xterm_springgreen2b", code: "\x1b[38;5;47m"},
    AnsiCode { short_name: Some("springgreen1"), long_name: "xterm_springgreen1", code: "\x1b[38;5;48m"},
    AnsiCode { short_name: Some("mediumspringgreen"), long_name: "xterm_mediumspringgreen", code: "\x1b[38;5;49m"},
    AnsiCode { short_name: Some("cyan2"), long_name: "xterm_cyan2", code: "\x1b[38;5;50m"},
    AnsiCode { short_name: Some("cyan1"), long_name: "xterm_cyan1", code: "\x1b[38;5;51m"},
    AnsiCode { short_name: Some("darkreda"), long_name: "xterm_darkreda", code: "\x1b[38;5;52m"},
    AnsiCode { short_name: Some("deeppink4a"), long_name: "xterm_deeppink4a", code: "\x1b[38;5;53m"},
    AnsiCode { short_name: Some("purple4a"), long_name: "xterm_purple4a", code: "\x1b[38;5;54m"},
    AnsiCode { short_name: Some("purple4b"), long_name: "xterm_purple4b", code: "\x1b[38;5;55m"},
    AnsiCode { short_name: Some("purple3"), long_name: "xterm_purple3", code: "\x1b[38;5;56m"},
    AnsiCode { short_name: Some("blueviolet"), long_name: "xterm_blueviolet", code: "\x1b[38;5;57m"},
    AnsiCode { short_name: Some("orange4a"), long_name: "xterm_orange4a", code: "\x1b[38;5;58m"},
    AnsiCode { short_name: Some("grey37"), long_name: "xterm_grey37", code: "\x1b[38;5;59m"},
    AnsiCode { short_name: Some("mediumpurple4"), long_name: "xterm_mediumpurple4", code: "\x1b[38;5;60m"},
    AnsiCode { short_name: Some("slateblue3a"), long_name: "xterm_slateblue3a", code: "\x1b[38;5;61m"},
    AnsiCode { short_name: Some("slateblue3b"), long_name: "xterm_slateblue3b", code: "\x1b[38;5;62m"},
    AnsiCode { short_name: Some("royalblue1"), long_name: "xterm_royalblue1", code: "\x1b[38;5;63m"},
    AnsiCode { short_name: Some("chartreuse4"), long_name: "xterm_chartreuse4", code: "\x1b[38;5;64m"},
    AnsiCode { short_name: Some("darkseagreen4a"), long_name: "xterm_darkseagreen4a", code: "\x1b[38;5;65m"},
    AnsiCode { short_name: Some("paleturquoise4"), long_name: "xterm_paleturquoise4", code: "\x1b[38;5;66m"},
    AnsiCode { short_name: Some("steelblue"), long_name: "xterm_steelblue", code: "\x1b[38;5;67m"},
    AnsiCode { short_name: Some("steelblue3"), long_name: "xterm_steelblue3", code: "\x1b[38;5;68m"},
    AnsiCode { short_name: Some("cornflowerblue"), long_name: "xterm_cornflowerblue", code: "\x1b[38;5;69m"},
    AnsiCode { short_name: Some("chartreuse3a"), long_name: "xterm_chartreuse3a", code: "\x1b[38;5;70m"},
    AnsiCode { short_name: Some("darkseagreen4b"), long_name: "xterm_darkseagreen4b", code: "\x1b[38;5;71m"},
    AnsiCode { short_name: Some("cadetbluea"), long_name: "xterm_cadetbluea", code: "\x1b[38;5;72m"},
    AnsiCode { short_name: Some("cadetblueb"), long_name: "xterm_cadetblueb", code: "\x1b[38;5;73m"},
    AnsiCode { short_name: Some("skyblue3"), long_name: "xterm_skyblue3", code: "\x1b[38;5;74m"},
    AnsiCode { short_name: Some("steelblue1a"), long_name: "xterm_steelblue1a", code: "\x1b[38;5;75m"},
    AnsiCode { short_name: Some("chartreuse3b"), long_name: "xterm_chartreuse3b", code: "\x1b[38;5;76m"},
    AnsiCode { short_name: Some("palegreen3a"), long_name: "xterm_palegreen3a", code: "\x1b[38;5;77m"},
    AnsiCode { short_name: Some("seagreen3"), long_name: "xterm_seagreen3", code: "\x1b[38;5;78m"},
    AnsiCode { short_name: Some("aquamarine3"), long_name: "xterm_aquamarine3", code: "\x1b[38;5;79m"},
    AnsiCode { short_name: Some("mediumturquoise"), long_name: "xterm_mediumturquoise", code: "\x1b[38;5;80m"},
    AnsiCode { short_name: Some("steelblue1b"), long_name: "xterm_steelblue1b", code: "\x1b[38;5;81m"},
    AnsiCode { short_name: Some("chartreuse2a"), long_name: "xterm_chartreuse2a", code: "\x1b[38;5;82m"},
    AnsiCode { short_name: Some("seagreen2"), long_name: "xterm_seagreen2", code: "\x1b[38;5;83m"},
    AnsiCode { short_name: Some("seagreen1a"), long_name: "xterm_seagreen1a", code: "\x1b[38;5;84m"},
    AnsiCode { short_name: Some("seagreen1b"), long_name: "xterm_seagreen1b", code: "\x1b[38;5;85m"},
    AnsiCode { short_name: Some("aquamarine1a"), long_name: "xterm_aquamarine1a", code: "\x1b[38;5;86m"},
    AnsiCode { short_name: Some("darkslategray2"), long_name: "xterm_darkslategray2", code: "\x1b[38;5;87m"},
    AnsiCode { short_name: Some("darkredb"), long_name: "xterm_darkredb", code: "\x1b[38;5;88m"},
    AnsiCode { short_name: Some("deeppink4b"), long_name: "xterm_deeppink4b", code: "\x1b[38;5;89m"},
    AnsiCode { short_name: Some("darkmagentaa"), long_name: "xterm_darkmagentaa", code: "\x1b[38;5;90m"},
    AnsiCode { short_name: Some("darkmagentab"), long_name: "xterm_darkmagentab", code: "\x1b[38;5;91m"},
    AnsiCode { short_name: Some("darkvioleta"), long_name: "xterm_darkvioleta", code: "\x1b[38;5;92m"},
    AnsiCode { short_name: Some("xpurpleb"), long_name: "xterm_purpleb", code: "\x1b[38;5;93m"},
    AnsiCode { short_name: Some("orange4b"), long_name: "xterm_orange4b", code: "\x1b[38;5;94m"},
    AnsiCode { short_name: Some("lightpink4"), long_name: "xterm_lightpink4", code: "\x1b[38;5;95m"},
    AnsiCode { short_name: Some("plum4"), long_name: "xterm_plum4", code: "\x1b[38;5;96m"},
    AnsiCode { short_name: Some("mediumpurple3a"), long_name: "xterm_mediumpurple3a", code: "\x1b[38;5;97m"},
    AnsiCode { short_name: Some("mediumpurple3b"), long_name: "xterm_mediumpurple3b", code: "\x1b[38;5;98m"},
    AnsiCode { short_name: Some("slateblue1"), long_name: "xterm_slateblue1", code: "\x1b[38;5;99m"},
    AnsiCode { short_name: Some("yellow4a"), long_name: "xterm_yellow4a", code: "\x1b[38;5;100m"},
    AnsiCode { short_name: Some("wheat4"), long_name: "xterm_wheat4", code: "\x1b[38;5;101m"},
    AnsiCode { short_name: Some("grey53"), long_name: "xterm_grey53", code: "\x1b[38;5;102m"},
    AnsiCode { short_name: Some("lightslategrey"), long_name: "xterm_lightslategrey", code: "\x1b[38;5;103m"},
    AnsiCode { short_name: Some("mediumpurple"), long_name: "xterm_mediumpurple", code: "\x1b[38;5;104m"},
    AnsiCode { short_name: Some("lightslateblue"), long_name: "xterm_lightslateblue", code: "\x1b[38;5;105m"},
    AnsiCode { short_name: Some("yellow4b"), long_name: "xterm_yellow4b", code: "\x1b[38;5;106m"},
    AnsiCode { short_name: Some("darkolivegreen3a"), long_name: "xterm_darkolivegreen3a", code: "\x1b[38;5;107m"},
    AnsiCode { short_name: Some("darkseagreen"), long_name: "xterm_darkseagreen", code: "\x1b[38;5;108m"},
    AnsiCode { short_name: Some("lightskyblue3a"), long_name: "xterm_lightskyblue3a", code: "\x1b[38;5;109m"},
    AnsiCode { short_name: Some("lightskyblue3b"), long_name: "xterm_lightskyblue3b", code: "\x1b[38;5;110m"},
    AnsiCode { short_name: Some("skyblue2"), long_name: "xterm_skyblue2", code: "\x1b[38;5;111m"},
    AnsiCode { short_name: Some("chartreuse2b"), long_name: "xterm_chartreuse2b", code: "\x1b[38;5;112m"},
    AnsiCode { short_name: Some("darkolivegreen3b"), long_name: "xterm_darkolivegreen3b", code: "\x1b[38;5;113m"},
    AnsiCode { short_name: Some("palegreen3b"), long_name: "xterm_palegreen3b", code: "\x1b[38;5;114m"},
    AnsiCode { short_name: Some("darkseagreen3a"), long_name: "xterm_darkseagreen3a", code: "\x1b[38;5;115m"},
    AnsiCode { short_name: Some("darkslategray3"), long_name: "xterm_darkslategray3", code: "\x1b[38;5;116m"},
    AnsiCode { short_name: Some("skyblue1"), long_name: "xterm_skyblue1", code: "\x1b[38;5;117m"},
    AnsiCode { short_name: Some("chartreuse1"), long_name: "xterm_chartreuse1", code: "\x1b[38;5;118m"},
    AnsiCode { short_name: Some("lightgreena"), long_name: "xterm_lightgreena", code: "\x1b[38;5;119m"},
    AnsiCode { short_name: Some("lightgreenb"), long_name: "xterm_lightgreenb", code: "\x1b[38;5;120m"},
    AnsiCode { short_name: Some("palegreen1a"), long_name: "xterm_palegreen1a", code: "\x1b[38;5;121m"},
    AnsiCode { short_name: Some("aquamarine1b"), long_name: "xterm_aquamarine1b", code: "\x1b[38;5;122m"},
    AnsiCode { short_name: Some("darkslategray1"), long_name: "xterm_darkslategray1", code: "\x1b[38;5;123m"},
    AnsiCode { short_name: Some("red3a"), long_name: "xterm_red3a", code: "\x1b[38;5;124m"},
    AnsiCode { short_name: Some("deeppink4c"), long_name: "xterm_deeppink4c", code: "\x1b[38;5;125m"},
    AnsiCode { short_name: Some("mediumvioletred"), long_name: "xterm_mediumvioletred", code: "\x1b[38;5;126m"},
    AnsiCode { short_name: Some("magenta3"), long_name: "xterm_magenta3", code: "\x1b[38;5;127m"},
    AnsiCode { short_name: Some("darkvioletb"), long_name: "xterm_darkvioletb", code: "\x1b[38;5;128m"},
    AnsiCode { short_name: Some("xpurplec"), long_name: "xterm_purplec", code: "\x1b[38;5;129m"},
    AnsiCode { short_name: Some("darkorange3a"), long_name: "xterm_darkorange3a", code: "\x1b[38;5;130m"},
    AnsiCode { short_name: Some("indianreda"), long_name: "xterm_indianreda", code: "\x1b[38;5;131m"},
    AnsiCode { short_name: Some("hotpink3a"), long_name: "xterm_hotpink3a", code: "\x1b[38;5;132m"},
    AnsiCode { short_name: Some("mediumorchid3"), long_name: "xterm_mediumorchid3", code: "\x1b[38;5;133m"},
    AnsiCode { short_name: Some("mediumorchid"), long_name: "xterm_mediumorchid", code: "\x1b[38;5;134m"},
    AnsiCode { short_name: Some("mediumpurple2a"), long_name: "xterm_mediumpurple2a", code: "\x1b[38;5;135m"},
    AnsiCode { short_name: Some("darkgoldenrod"), long_name: "xterm_darkgoldenrod", code: "\x1b[38;5;136m"},
    AnsiCode { short_name: Some("lightsalmon3a"), long_name: "xterm_lightsalmon3a", code: "\x1b[38;5;137m"},
    AnsiCode { short_name: Some("rosybrown"), long_name: "xterm_rosybrown", code: "\x1b[38;5;138m"},
    AnsiCode { short_name: Some("grey63"), long_name: "xterm_grey63", code: "\x1b[38;5;139m"},
    AnsiCode { short_name: Some("mediumpurple2b"), long_name: "xterm_mediumpurple2b", code: "\x1b[38;5;140m"},
    AnsiCode { short_name: Some("mediumpurple1"), long_name: "xterm_mediumpurple1", code: "\x1b[38;5;141m"},
    AnsiCode { short_name: Some("gold3a"), long_name: "xterm_gold3a", code: "\x1b[38;5;142m"},
    AnsiCode { short_name: Some("darkkhaki"), long_name: "xterm_darkkhaki", code: "\x1b[38;5;143m"},
    AnsiCode { short_name: Some("navajowhite3"), long_name: "xterm_navajowhite3", code: "\x1b[38;5;144m"},
    AnsiCode { short_name: Some("grey69"), long_name: "xterm_grey69", code: "\x1b[38;5;145m"},
    AnsiCode { short_name: Some("lightsteelblue3"), long_name: "xterm_lightsteelblue3", code: "\x1b[38;5;146m"},
    AnsiCode { short_name: Some("lightsteelblue"), long_name: "xterm_lightsteelblue", code: "\x1b[38;5;147m"},
    AnsiCode { short_name: Some("yellow3a"), long_name: "xterm_yellow3a", code: "\x1b[38;5;148m"},
    AnsiCode { short_name: Some("darkolivegreen3c"), long_name: "xterm_darkolivegreen3c", code: "\x1b[38;5;149m"},
    AnsiCode { short_name: Some("darkseagreen3b"), long_name: "xterm_darkseagreen3b", code: "\x1b[38;5;150m"},
    AnsiCode { short_name: Some("darkseagreen2a"), long_name: "xterm_darkseagreen2a", code: "\x1b[38;5;151m"},
    AnsiCode { short_name: Some("lightcyan3"), long_name: "xterm_lightcyan3", code: "\x1b[38;5;152m"},
    AnsiCode { short_name: Some("lightskyblue1"), long_name: "xterm_lightskyblue1", code: "\x1b[38;5;153m"},
    AnsiCode { short_name: Some("greenyellow"), long_name: "xterm_greenyellow", code: "\x1b[38;5;154m"},
    AnsiCode { short_name: Some("darkolivegreen2"), long_name: "xterm_darkolivegreen2", code: "\x1b[38;5;155m"},
    AnsiCode { short_name: Some("palegreen1b"), long_name: "xterm_palegreen1b", code: "\x1b[38;5;156m"},
    AnsiCode { short_name: Some("darkseagreen2b"), long_name: "xterm_darkseagreen2b", code: "\x1b[38;5;157m"},
    AnsiCode { short_name: Some("darkseagreen1a"), long_name: "xterm_darkseagreen1a", code: "\x1b[38;5;158m"},
    AnsiCode { short_name: Some("paleturquoise1"), long_name: "xterm_paleturquoise1", code: "\x1b[38;5;159m"},
    AnsiCode { short_name: Some("red3b"), long_name: "xterm_red3b", code: "\x1b[38;5;160m"},
    AnsiCode { short_name: Some("deeppink3a"), long_name: "xterm_deeppink3a", code: "\x1b[38;5;161m"},
    AnsiCode { short_name: Some("deeppink3b"), long_name: "xterm_deeppink3b", code: "\x1b[38;5;162m"},
    AnsiCode { short_name: Some("magenta3a"), long_name: "xterm_magenta3a", code: "\x1b[38;5;163m"},
    AnsiCode { short_name: Some("magenta3b"), long_name: "xterm_magenta3b", code: "\x1b[38;5;164m"},
    AnsiCode { short_name: Some("magenta2a"), long_name: "xterm_magenta2a", code: "\x1b[38;5;165m"},
    AnsiCode { short_name: Some("darkorange3b"), long_name: "xterm_darkorange3b", code: "\x1b[38;5;166m"},
    AnsiCode { short_name: Some("indianredb"), long_name: "xterm_indianredb", code: "\x1b[38;5;167m"},
    AnsiCode { short_name: Some("hotpink3b"), long_name: "xterm_hotpink3b", code: "\x1b[38;5;168m"},
    AnsiCode { short_name: Some("hotpink2"), long_name: "xterm_hotpink2", code: "\x1b[38;5;169m"},
    AnsiCode { short_name: Some("orchid"), long_name: "xterm_orchid", code: "\x1b[38;5;170m"},
    AnsiCode { short_name: Some("mediumorchid1a"), long_name: "xterm_mediumorchid1a", code: "\x1b[38;5;171m"},
    AnsiCode { short_name: Some("orange3"), long_name: "xterm_orange3", code: "\x1b[38;5;172m"},
    AnsiCode { short_name: Some("lightsalmon3b"), long_name: "xterm_lightsalmon3b", code: "\x1b[38;5;173m"},
    AnsiCode { short_name: Some("lightpink3"), long_name: "xterm_lightpink3", code: "\x1b[38;5;174m"},
    AnsiCode { short_name: Some("pink3"), long_name: "xterm_pink3", code: "\x1b[38;5;175m"},
    AnsiCode { short_name: Some("plum3"), long_name: "xterm_plum3", code: "\x1b[38;5;176m"},
    AnsiCode { short_name: Some("violet"), long_name: "xterm_violet", code: "\x1b[38;5;177m"},
    AnsiCode { short_name: Some("gold3b"), long_name: "xterm_gold3b", code: "\x1b[38;5;178m"},
    AnsiCode { short_name: Some("lightgoldenrod3"), long_name: "xterm_lightgoldenrod3", code: "\x1b[38;5;179m"},
    AnsiCode { short_name: Some("tan"), long_name: "xterm_tan", code: "\x1b[38;5;180m"},
    AnsiCode { short_name: Some("mistyrose3"), long_name: "xterm_mistyrose3", code: "\x1b[38;5;181m"},
    AnsiCode { short_name: Some("thistle3"), long_name: "xterm_thistle3", code: "\x1b[38;5;182m"},
    AnsiCode { short_name: Some("plum2"), long_name: "xterm_plum2", code: "\x1b[38;5;183m"},
    AnsiCode { short_name: Some("yellow3b"), long_name: "xterm_yellow3b", code: "\x1b[38;5;184m"},
    AnsiCode { short_name: Some("khaki3"), long_name: "xterm_khaki3", code: "\x1b[38;5;185m"},
    AnsiCode { short_name: Some("lightgoldenrod2"), long_name: "xterm_lightgoldenrod2", code: "\x1b[38;5;186m"},
    AnsiCode { short_name: Some("lightyellow3"), long_name: "xterm_lightyellow3", code: "\x1b[38;5;187m"},
    AnsiCode { short_name: Some("grey84"), long_name: "xterm_grey84", code: "\x1b[38;5;188m"},
    AnsiCode { short_name: Some("lightsteelblue1"), long_name: "xterm_lightsteelblue1", code: "\x1b[38;5;189m"},
    AnsiCode { short_name: Some("yellow2"), long_name: "xterm_yellow2", code: "\x1b[38;5;190m"},
    AnsiCode { short_name: Some("darkolivegreen1a"), long_name: "xterm_darkolivegreen1a", code: "\x1b[38;5;191m"},
    AnsiCode { short_name: Some("darkolivegreen1b"), long_name: "xterm_darkolivegreen1b", code: "\x1b[38;5;192m"},
    AnsiCode { short_name: Some("darkseagreen1b"), long_name: "xterm_darkseagreen1b", code: "\x1b[38;5;193m"},
    AnsiCode { short_name: Some("honeydew2"), long_name: "xterm_honeydew2", code: "\x1b[38;5;194m"},
    AnsiCode { short_name: Some("lightcyan1"), long_name: "xterm_lightcyan1", code: "\x1b[38;5;195m"},
    AnsiCode { short_name: Some("red1"), long_name: "xterm_red1", code: "\x1b[38;5;196m"},
    AnsiCode { short_name: Some("deeppink2"), long_name: "xterm_deeppink2", code: "\x1b[38;5;197m"},
    AnsiCode { short_name: Some("deeppink1a"), long_name: "xterm_deeppink1a", code: "\x1b[38;5;198m"},
    AnsiCode { short_name: Some("deeppink1b"), long_name: "xterm_deeppink1b", code: "\x1b[38;5;199m"},
    AnsiCode { short_name: Some("magenta2b"), long_name: "xterm_magenta2b", code: "\x1b[38;5;200m"},
    AnsiCode { short_name: Some("magenta1"), long_name: "xterm_magenta1", code: "\x1b[38;5;201m"},
    AnsiCode { short_name: Some("orangered1"), long_name: "xterm_orangered1", code: "\x1b[38;5;202m"},
    AnsiCode { short_name: Some("indianred1a"), long_name: "xterm_indianred1a", code: "\x1b[38;5;203m"},
    AnsiCode { short_name: Some("indianred1b"), long_name: "xterm_indianred1b", code: "\x1b[38;5;204m"},
    AnsiCode { short_name: Some("hotpinka"), long_name: "xterm_hotpinka", code: "\x1b[38;5;205m"},
    AnsiCode { short_name: Some("hotpinkb"), long_name: "xterm_hotpinkb", code: "\x1b[38;5;206m"},
    AnsiCode { short_name: Some("mediumorchid1b"), long_name: "xterm_mediumorchid1b", code: "\x1b[38;5;207m"},
    AnsiCode { short_name: Some("darkorange"), long_name: "xterm_darkorange", code: "\x1b[38;5;208m"},
    AnsiCode { short_name: Some("salmon1"), long_name: "xterm_salmon1", code: "\x1b[38;5;209m"},
    AnsiCode { short_name: Some("lightcoral"), long_name: "xterm_lightcoral", code: "\x1b[38;5;210m"},
    AnsiCode { short_name: Some("palevioletred1"), long_name: "xterm_palevioletred1", code: "\x1b[38;5;211m"},
    AnsiCode { short_name: Some("orchid2"), long_name: "xterm_orchid2", code: "\x1b[38;5;212m"},
    AnsiCode { short_name: Some("orchid1"), long_name: "xterm_orchid1", code: "\x1b[38;5;213m"},
    AnsiCode { short_name: Some("orange1"), long_name: "xterm_orange1", code: "\x1b[38;5;214m"},
    AnsiCode { short_name: Some("sandybrown"), long_name: "xterm_sandybrown", code: "\x1b[38;5;215m"},
    AnsiCode { short_name: Some("lightsalmon1"), long_name: "xterm_lightsalmon1", code: "\x1b[38;5;216m"},
    AnsiCode { short_name: Some("lightpink1"), long_name: "xterm_lightpink1", code: "\x1b[38;5;217m"},
    AnsiCode { short_name: Some("pink1"), long_name: "xterm_pink1", code: "\x1b[38;5;218m"},
    AnsiCode { short_name: Some("plum1"), long_name: "xterm_plum1", code: "\x1b[38;5;219m"},
    AnsiCode { short_name: Some("gold1"), long_name: "xterm_gold1", code: "\x1b[38;5;220m"},
    AnsiCode { short_name: Some("lightgoldenrod2a"), long_name: "xterm_lightgoldenrod2a", code: "\x1b[38;5;221m"},
    AnsiCode { short_name: Some("lightgoldenrod2b"), long_name: "xterm_lightgoldenrod2b", code: "\x1b[38;5;222m"},
    AnsiCode { short_name: Some("navajowhite1"), long_name: "xterm_navajowhite1", code: "\x1b[38;5;223m"},
    AnsiCode { short_name: Some("mistyrose1"), long_name: "xterm_mistyrose1", code: "\x1b[38;5;224m"},
    AnsiCode { short_name: Some("thistle1"), long_name: "xterm_thistle1", code: "\x1b[38;5;225m"},
    AnsiCode { short_name: Some("yellow1"), long_name: "xterm_yellow1", code: "\x1b[38;5;226m"},
    AnsiCode { short_name: Some("lightgoldenrod1"), long_name: "xterm_lightgoldenrod1", code: "\x1b[38;5;227m"},
    AnsiCode { short_name: Some("khaki1"), long_name: "xterm_khaki1", code: "\x1b[38;5;228m"},
    AnsiCode { short_name: Some("wheat1"), long_name: "xterm_wheat1", code: "\x1b[38;5;229m"},
    AnsiCode { short_name: Some("cornsilk1"), long_name: "xterm_cornsilk1", code: "\x1b[38;5;230m"},
    AnsiCode { short_name: Some("grey100"), long_name: "xterm_grey100", code: "\x1b[38;5;231m"},
    AnsiCode { short_name: Some("grey3"), long_name: "xterm_grey3", code: "\x1b[38;5;232m"},
    AnsiCode { short_name: Some("grey7"), long_name: "xterm_grey7", code: "\x1b[38;5;233m"},
    AnsiCode { short_name: Some("grey11"), long_name: "xterm_grey11", code: "\x1b[38;5;234m"},
    AnsiCode { short_name: Some("grey15"), long_name: "xterm_grey15", code: "\x1b[38;5;235m"},
    AnsiCode { short_name: Some("grey19"), long_name: "xterm_grey19", code: "\x1b[38;5;236m"},
    AnsiCode { short_name: Some("grey23"), long_name: "xterm_grey23", code: "\x1b[38;5;237m"},
    AnsiCode { short_name: Some("grey27"), long_name: "xterm_grey27", code: "\x1b[38;5;238m"},
    AnsiCode { short_name: Some("grey30"), long_name: "xterm_grey30", code: "\x1b[38;5;239m"},
    AnsiCode { short_name: Some("grey35"), long_name: "xterm_grey35", code: "\x1b[38;5;240m"},
    AnsiCode { short_name: Some("grey39"), long_name: "xterm_grey39", code: "\x1b[38;5;241m"},
    AnsiCode { short_name: Some("grey42"), long_name: "xterm_grey42", code: "\x1b[38;5;242m"},
    AnsiCode { short_name: Some("grey46"), long_name: "xterm_grey46", code: "\x1b[38;5;243m"},
    AnsiCode { short_name: Some("grey50"), long_name: "xterm_grey50", code: "\x1b[38;5;244m"},
    AnsiCode { short_name: Some("grey54"), long_name: "xterm_grey54", code: "\x1b[38;5;245m"},
    AnsiCode { short_name: Some("grey58"), long_name: "xterm_grey58", code: "\x1b[38;5;246m"},
    AnsiCode { short_name: Some("grey62"), long_name: "xterm_grey62", code: "\x1b[38;5;247m"},
    AnsiCode { short_name: Some("grey66"), long_name: "xterm_grey66", code: "\x1b[38;5;248m"},
    AnsiCode { short_name: Some("grey70"), long_name: "xterm_grey70", code: "\x1b[38;5;249m"},
    AnsiCode { short_name: Some("grey74"), long_name: "xterm_grey74", code: "\x1b[38;5;250m"},
    AnsiCode { short_name: Some("grey78"), long_name: "xterm_grey78", code: "\x1b[38;5;251m"},
    AnsiCode { short_name: Some("grey82"), long_name: "xterm_grey82", code: "\x1b[38;5;252m"},
    AnsiCode { short_name: Some("grey85"), long_name: "xterm_grey85", code: "\x1b[38;5;253m"},
    AnsiCode { short_name: Some("grey89"), long_name: "xterm_grey89", code: "\x1b[38;5;254m"},
    AnsiCode { short_name: Some("grey93"), long_name: "xterm_grey93", code: "\x1b[38;5;255m"},

    // Attribute, SGR (Select Graphic Rendition) style codes
    AnsiCode { short_name: Some("n"), long_name: "attr_normal", code: "\x1b[0m"},
    AnsiCode { short_name: Some("bo"), long_name: "attr_bold", code: "\x1b[1m"},
    AnsiCode { short_name: Some("d"), long_name: "attr_dimmed", code: "\x1b[2m"},
    AnsiCode { short_name: Some("i"), long_name: "attr_italic", code: "\x1b[3m"},
    AnsiCode { short_name: Some("u"), long_name: "attr_underline", code: "\x1b[4m"},

    // NOTE: Most modern terminals ignore SGR codes 5 & 6 as they are considered distracting or even 
    // seizure-triggering for some users. We're including them here for completeness and compatibility with older terminals.
    AnsiCode { short_name: Some("bl"), long_name: "attr_blink", code: "\x1b[5m"},
    AnsiCode { short_name: Some("bf"), long_name: "attr_blink_fast", code: "\x1b[6m"},

    AnsiCode { short_name: Some("re"), long_name: "attr_reverse", code: "\x1b[7m"},
    AnsiCode { short_name: Some("h"), long_name: "attr_hidden", code: "\x1b[8m"},
    AnsiCode { short_name: Some("s"), long_name: "attr_strike", code: "\x1b[9m"},

    // NOTE: Double underline (SGR 21) is not widely supported and may be interpreted as "reset bold" in some terminals.
    // For resetting bold or dim text, use SGR 22 instead.
    AnsiCode{ short_name: Some("du"), long_name: "attr_double_underline", code: "\x1b[21m"},

    // Reset SGR (Select Graphic Rendition) codes...
    AnsiCode{ short_name: Some("rst"), long_name: "reset", code: "\x1b[0m"},
    AnsiCode{ short_name: Some("rst_bo"), long_name: "reset_bold", code: "\x1b[22m"},
    AnsiCode{ short_name: Some("rst_d"), long_name: "reset_dimmed", code: "\x1b[22m"},
    AnsiCode{ short_name: Some("rst_i"), long_name: "reset_italic", code: "\x1b[23m"},
    AnsiCode{ short_name: Some("rst_u"), long_name: "reset_underline", code: "\x1b[24m"},
    AnsiCode{ short_name: Some("rst_bl"), long_name: "reset_blink", code: "\x1b[25m"},
    // NB. SGR 26 was reserved in the spec but never used
    AnsiCode{ short_name: Some("rst_re"), long_name: "reset_reverse", code: "\x1b[27m"},
    AnsiCode{ short_name: Some("rst_h"), long_name: "reset_hidden", code: "\x1b[28m"},
    AnsiCode{ short_name: Some("rst_s"), long_name: "reset_strike", code: "\x1b[29m"},

    // Reference for ansi codes https://gist.github.com/fnky/458719343aabd01cfb17a3a4f7296797
    // Another good reference http://ascii-table.com/ansi-escape-sequences.php

    // For setting title like `echo [(char title) (pwd) (char bel)] | str join`
    AnsiCode{short_name: None, long_name:"title", code: "\x1b]2;"}, // ESC]2; xterm sets window title using OSC syntax escapes

    // Ansi Erase Sequences
    AnsiCode{ short_name: None, long_name:"clear_screen", code: "\x1b[J"}, // clears the screen
    AnsiCode{ short_name: None, long_name:"clear_screen_from_cursor_to_end", code: "\x1b[0J"}, // clears from cursor until end of screen
    AnsiCode{ short_name: None, long_name:"clear_screen_from_cursor_to_beginning", code: "\x1b[1J"}, // clears from cursor to beginning of screen
    AnsiCode{ short_name: Some("cls"), long_name:"clear_entire_screen", code: "\x1b[2J"}, // clears the entire screen
    AnsiCode{ short_name: Some("clsb"), long_name:"clear_entire_screen_plus_buffer", code: "\x1b[2J\x1b[3J"}, // clear entire screen and delete all lines saved in the scrollback buffer
    AnsiCode{ short_name: Some("clb"), long_name:"clear_scrollback_buffer", code: "\x1b[3J"}, // clear entire screen and delete all lines saved in the scrollback buffer
    AnsiCode{ short_name: None, long_name:"erase_line", code: "\x1b[K"},                   // clears the current line
    AnsiCode{ short_name: None, long_name:"erase_line_from_cursor_to_end", code: "\x1b[0K"}, // clears from cursor to end of line
    AnsiCode{ short_name: None, long_name:"erase_line_from_cursor_to_beginning", code: "\x1b[1K"}, // clears from cursor to start of line
    AnsiCode{ short_name: None, long_name:"erase_entire_line", code: "\x1b[2K"},                   // clears entire line

    // Turn on/off cursor
    AnsiCode{ short_name: None, long_name:"cursor_off", code: "\x1b[?25l"},
    AnsiCode{ short_name: None, long_name:"cursor_on", code: "\x1b[?25h"},
    AnsiCode{ short_name: Some("home"), long_name:"cursor_home", code: "\x1b[H"},

    // Turn on/off blinking
    AnsiCode{ short_name: None, long_name:"cursor_blink_off", code: "\x1b[?12l"},
    AnsiCode{ short_name: None, long_name:"cursor_blink_on", code: "\x1b[?12h"},

    // Cursor position in ESC [ <r>;<c>R where r = row and c = column
    AnsiCode{ short_name: None, long_name:"cursor_position", code: "\x1b[6n"},
    // Move cursor one character left
    AnsiCode{ short_name: None, long_name:"cursor_left", code: "\x1b[D"},
    // Move cursor one character right
    AnsiCode{ short_name: None, long_name:"cursor_right", code: "\x1b[C"},
    // Move cursor one line up
    AnsiCode{ short_name: None, long_name:"cursor_up", code: "\x1b[A"},
    // Move cursor one line down
    AnsiCode{ short_name: None, long_name:"cursor_down", code: "\x1b[B"},

    // Report Terminal Identity
    AnsiCode{ short_name: None, long_name:"identity", code: "\x1b[0c"},

    // Ansi escape only - CSI command
    AnsiCode{ short_name: Some("esc"), long_name: "escape", code: "\x1b"},
    // Ansi escape only - CSI command
    AnsiCode{ short_name: Some("csi"), long_name: "escape_left", code: "\x1b["},
    // OSC escape (Operating system command)
    AnsiCode{ short_name: Some("osc"), long_name:"escape_right", code: "\x1b]"},
    // OSC string terminator
    AnsiCode{ short_name: Some("st"), long_name:"string_terminator", code: "\x1b\\"},

    // Ansi Rgb - Needs to be 32;2;r;g;b or 48;2;r;g;b
    // assuming the rgb will be passed via command and no here
    AnsiCode{ short_name: None, long_name:"rgb_fg", code: "\x1b[38;2;"},
    AnsiCode{ short_name: None, long_name:"rgb_bg", code: "\x1b[48;2;"},

    // Ansi color index - Needs 38;5;idx or 48;5;idx where idx = 0 to 255
    AnsiCode{ short_name: Some("idx_fg"), long_name: "color_idx_fg", code: "\x1b[38;5;"},
    AnsiCode{ short_name: Some("idx_bg"), long_name:"color_idx_bg", code: "\x1b[48;5;"},

    // Returns terminal size like "[<r>;<c>R" where r is rows and c is columns
    // This should work assuming your terminal is not greater than 999x999
    AnsiCode{ short_name: None, long_name:"size", code: "\x1b[s\x1b[999;999H\x1b[6n\x1b[u"}
];
static CODE_MAP: LazyLock<HashMap<&'static str, &'static str>> =
    LazyLock::new(|| build_ansi_hashmap(CODE_LIST));

static KNOWN_NAMES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut names = Vec::with_capacity(CODE_LIST.len() * 2);
    for code in CODE_LIST {
        names.push(code.long_name);
        if let Some(short) = code.short_name {
            names.push(short);
        }
    }
    names
});

impl Command for Ansi {
    fn name(&self) -> &str {
        "ansi"
    }

    fn signature(&self) -> Signature {
        Signature::build("ansi")
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .param(Parameter::Optional(
                PositionalArg::new("code", SyntaxShape::Any)
                    .completion(Completion::new_list(&KNOWN_NAMES))
                    .desc("The name of the code to use (from `ansi -l`).")
            ))
            .switch(
                "escape", // \x1b[
                r"escape sequence without the escape character(s) ('\x1b[' is not required)",
                Some('e'),
            )
            .switch(
                "osc", // \x1b]
                r"operating system command (osc) escape sequence without the escape character(s) ('\x1b]' is not required)",
                Some('o'),
            )
            .switch("list", "List available ansi code names.", Some('l'))
            .allow_variants_without_examples(true)
            .category(Category::Platform)
    }

    fn is_const(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Output ANSI codes to change color and style of text."
    }

    fn extra_description(&self) -> &str {
        "An introduction to what ANSI escape sequences are can be found in the
\u{1b}]8;;https://en.wikipedia.org/wiki/ANSI_escape_code\u{1b}\\ANSI escape code\u{1b}]8;;\u{1b}\\ Wikipedia page.

Escape sequences usual values:
╭────┬────────────┬────────┬────────┬─────────╮
│  # │    type    │ normal │ bright │  name   │
├────┼────────────┼────────┼────────┼─────────┤
│  0 │ foreground │     30 │     90 │ black   │
│  1 │ foreground │     31 │     91 │ red     │
│  2 │ foreground │     32 │     92 │ green   │
│  3 │ foreground │     33 │     93 │ yellow  │
│  4 │ foreground │     34 │     94 │ blue    │
│  5 │ foreground │     35 │     95 │ magenta │
│  5 │ foreground │     35 │     95 │ purple  │
│  6 │ foreground │     36 │     96 │ cyan    │
│  7 │ foreground │     37 │     97 │ white   │
│  8 │ foreground │     39 │        │ default │
│  9 │ background │     40 │    100 │ black   │
│ 10 │ background │     41 │    101 │ red     │
│ 11 │ background │     42 │    102 │ green   │
│ 12 │ background │     43 │    103 │ yellow  │
│ 13 │ background │     44 │    104 │ blue    │
│ 14 │ background │     45 │    105 │ magenta │
│ 14 │ background │     45 │    105 │ purple  │
│ 15 │ background │     46 │    106 │ cyan    │
│ 16 │ background │     47 │    107 │ white   │
│ 17 │ background │     49 │        │ default │
╰────┴────────────┴────────┴────────┴─────────╯

Escape sequences style attributes:
╭────┬────┬──────────────┬─────────────────────────────────────────╮
│  # │ id │ abbreviation │         description                     │
├────┼────┼──────────────┼─────────────────────────────────────────┤
│  0 │  0 │ rst          │ reset / normal display                  │
│  1 │  1 │ bo           │ bold on                                 │
│  2 │  2 │ d            │ dimmed on                               │
│  3 │  3 │ i            │ italic on (non-mono font)               │
│  4 │  4 │ u            │ underline on                            │
│  5 │  5 │ bl           │ blink on                                │
│  6 │  6 │ bf           │ fast blink on                           │
│  7 │  7 │ r            │ reverse video on                        │
│  8 │  8 │ h            │ hidden (invisible) on                   │
│  9 │  9 │ s            │ strike-through on                       │
│ 10 │ 21 │ rst_bo       │ bold or dimmed off                      │
│ 11 │ 22 │ du           │ double underline (not widely supported) │
│ 12 │ 23 │ rst_i        │ italic off (non-mono font)              │
│ 13 │ 24 │ rst_u        │ underline off                           │
│ 14 │ 25 │ rst_bl       │ blink off                               │
│ 15 │ 26 │              │ <reserved>                              │
│ 16 │ 27 │ rst_r        │ reverse video off                       │
│ 17 │ 28 │ rst_h        │ hidden (invisible) off                  │
│ 18 │ 29 │ rst_s        │ strike-through off                      │
╰────┴────┴──────────────┴─────────────────────────────────────────╯

Operating system commands:
╭───┬─────┬───────────────────────────────────────╮
│ # │ id  │              description              │
├───┼─────┼───────────────────────────────────────┤
│ 0 │   0 │ Set window title and icon name        │
│ 1 │   1 │ Set icon name                         │
│ 2 │   2 │ Set window title                      │
│ 3 │   4 │ Set/read color palette                │
│ 4 │   9 │ iTerm2 Grown notifications            │
│ 5 │  10 │ Set foreground color (x11 color spec) │
│ 6 │  11 │ Set background color (x11 color spec) │
│ 7 │ ... │ others                                │
╰───┴─────┴───────────────────────────────────────╯"
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Change color to green (see how the next example text will be green!)",
                example: "ansi green",
                result: Some(Value::test_string("\u{1b}[32m")),
            },
            Example {
                description: "Reset all styles and colors",
                example: "ansi reset",
                result: Some(Value::test_string("\u{1b}[0m")),
            },
            Example {
                description: "Use different colors and styles in the same text",
                example: "$'(ansi red_bold)Hello(ansi reset) (ansi green_dimmed)Nu(ansi reset) (ansi purple_italic)World(ansi reset)'",
                result: Some(Value::test_string(
                    "\u{1b}[1;31mHello\u{1b}[0m \u{1b}[2;32mNu\u{1b}[0m \u{1b}[3;35mWorld\u{1b}[0m",
                )),
            },
            Example {
                description: "The same example as above with short names",
                example: "$'(ansi rb)Hello(ansi rst) (ansi gd)Nu(ansi rst) (ansi pi)World(ansi rst)'",
                result: Some(Value::test_string(
                    "\u{1b}[1;31mHello\u{1b}[0m \u{1b}[2;32mNu\u{1b}[0m \u{1b}[3;35mWorld\u{1b}[0m",
                )),
            },
            Example {
                description: "Avoid resetting color when setting/resetting different style codes",
                example: "$'Set color to (ansi g)GREEN then style to (ansi bo)BOLD(ansi rst_bo) or (ansi d)DIMMED(ansi rst_d) or (ansi i)ITALICS(ansi rst_i) or (ansi u)UNDERLINE(ansi rst_u) or (ansi re)REVERSE(ansi rst_re) or (ansi h)HIDDEN(ansi rst_h) or (ansi s)STRIKE(ansi rst_s) then (ansi rst)reset everything'",
                result: Some(Value::test_string(
                    "Set color to \u{1b}[32mGREEN then style to \u{1b}[1mBOLD\u{1b}[22m or \u{1b}[2mDIMMED\u{1b}[22m or \u{1b}[3mITALICS\u{1b}[23m or \u{1b}[4mUNDERLINE\u{1b}[24m or \u{1b}[7mREVERSE\u{1b}[27m or \u{1b}[8mHIDDEN\u{1b}[28m or \u{1b}[9mSTRIKE\u{1b}[29m then \u{1b}[0mreset everything",
                )),
            },
            Example {
                description: "Use escape codes, without the '\\x1b['",
                example: r#"$"(ansi --escape '3;93;41m')Hello(ansi reset)"  # italic bright yellow on red background"#,
                result: Some(Value::test_string("\u{1b}[3;93;41mHello\u{1b}[0m")),
            },
            Example {
                description: "Use simple hex string",
                example: r#"$"(ansi '#4169E1')Hello(ansi reset)"  # royal blue foreground color"#,
                result: Some(Value::test_string("\u{1b}[38;2;65;105;225mHello\u{1b}[0m")),
            },
            Example {
                description: "Use structured escape codes",
                example: r#"let bold_blue_on_red = {  # `fg`, `bg`, `attr` are the acceptable keys, all other keys are considered invalid and will throw errors.
        fg: '#0000ff'
        bg: '#ff0000'
        attr: b
    }
    $"(ansi --escape $bold_blue_on_red)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[1;48;2;255;0;0;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
            Example {
                description: "Use structured escape codes with attribute name",
                example: r#"let strike_blue_on_red = {
        fg: '#0000ff'
        bg: '#ff0000'
        attr: strike
    }
    $"(ansi --escape $strike_blue_on_red)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[9;48;2;255;0;0;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
            Example {
                description: "Use structured escape codes with multiple attribute names",
                example: r#"let bold_italic_blue_on_red = {
        fg: '#0000ff'
        bg: '#ff0000'
        attr: 'bold italic'
    }
    $"(ansi --escape $bold_italic_blue_on_red)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[1;3;48;2;255;0;0;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
            Example {
                description: "Use structured escape codes with concatenated attribute codes",
                example: r#"let bold_italic_strike_blue_on_red = {
        fg: '#0000ff'
        bg: '#ff0000'
        attr: bis
    }
    $"(ansi --escape $bold_italic_strike_blue_on_red)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[1;3;9;48;2;255;0;0;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
            Example {
                description: "Use structured escape codes with attribute list (comma-separated)",
                example: r#"let bold_underline_blue = {
        fg: '#0000ff'
        attr: [b,underline]
    }
    $"(ansi --escape $bold_underline_blue)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[1;4;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
            Example {
                description: "Use structured escape codes with multiple attributes in list",
                example: r#"let styled_text = {
        fg: '#0000ff'
        bg: '#ff0000'
        attr: [bold, italic, strike]
    }
    $"(ansi --escape $styled_text)Hello, Nu World!(ansi reset)""#,
                result: Some(Value::test_string(
                    "\u{1b}[1;3;9;48;2;255;0;0;38;2;0;0;255mHello, Nu World!\u{1b}[0m",
                )),
            },
        ]
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["text-color", "text-style", "colors"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let list: bool = call.has_flag(engine_state, stack, "list")?;
        let escape: bool = call.has_flag(engine_state, stack, "escape")?;
        let osc: bool = call.has_flag(engine_state, stack, "osc")?;
        let use_ansi_coloring = stack
            .get_config(engine_state)
            .use_ansi_coloring
            .get(engine_state);

        if list {
            return Ok(generate_ansi_code_list(
                engine_state.signals().clone(),
                call.head,
                use_ansi_coloring,
            ));
        }

        // The code can now be one of the ansi abbreviations like green_bold
        // or it can be a record like this: { fg: "#ff0000" bg: "#00ff00" attr: bli }
        // this record is defined in nu-color-config crate
        let code: Value = match call.opt(engine_state, stack, 0)? {
            Some(c) => c,
            None => {
                return Err(ShellError::MissingParameter {
                    param_name: "code".into(),
                    span: call.head,
                });
            }
        };

        let output = heavy_lifting(code, escape, osc, stack, call)?;

        Ok(Value::string(output, call.head).into_pipeline_data())
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let list: bool = call.has_flag_const(working_set, stack, "list")?;
        let escape: bool = call.has_flag_const(working_set, stack, "escape")?;
        let osc: bool = call.has_flag_const(working_set, stack, "osc")?;
        let use_ansi_coloring = working_set
            .get_config()
            .use_ansi_coloring
            .get(working_set.permanent());

        if list {
            return Ok(generate_ansi_code_list(
                working_set.permanent().signals().clone(),
                call.head,
                use_ansi_coloring,
            ));
        }

        // The code can now be one of the ansi abbreviations like green_bold
        // or it can be a record like this: { fg: "#ff0000" bg: "#00ff00" attr: bli }
        // this record is defined in nu-color-config crate
        let code: Value = match call.opt_const(stack, 0)? {
            Some(c) => c,
            None => {
                return Err(ShellError::MissingParameter {
                    param_name: "code".into(),
                    span: call.head,
                });
            }
        };

        let output = heavy_lifting(code, escape, osc, &Stack::new(), call)?;

        Ok(Value::string(output, call.head).into_pipeline_data())
    }
}

fn process_attr_value(value: Value) -> Result<String, ShellError> {
    match value {
        Value::String { val, .. } => Ok(val),
        Value::List { vals, .. } => {
            let mut result = String::new();
            for (i, v) in vals.iter().enumerate() {
                if i > 0 {
                    result.push(' ');
                }
                result.push_str(&v.coerce_str()?);
            }
            Ok(result)
        }
        _ => Err(ShellError::TypeMismatch {
            err_message: "attr field must be a string or list of strings".into(),
            span: value.span(),
        }),
    }
}

fn heavy_lifting(
    code: Value,
    escape: bool,
    osc: bool,
    stack: &Stack,
    call: &Call,
) -> Result<String, ShellError> {
    let param_is_string = matches!(code, Value::String { .. });
    if escape && osc {
        return Err(ShellError::IncompatibleParameters {
            left_message: "escape".into(),
            left_span: call.get_flag_span(stack, "escape").unwrap_or(call.head),
            right_message: "osc".into(),
            right_span: call.get_flag_span(stack, "osc").unwrap_or(call.head),
        });
    }
    let code_string = if param_is_string {
        code.coerce_str().map_err(|_| ShellError::TypeMismatch {
            err_message: "Expected string value".into(),
            span: code.span(),
        })?
    } else {
        "".into()
    };
    let param_is_valid_string = param_is_string && !code_string.is_empty();
    if (escape || osc) && (param_is_valid_string) {
        let code_vec: Vec<char> = code_string.chars().collect();
        if code_vec[0] == '\\' {
            let span = call.get_flag_span(stack, "escape").unwrap_or(call.head);

            return Err(ShellError::TypeMismatch {
                err_message: "no need for escape characters".into(),
                span,
            });
        }
    }
    let output = if escape && param_is_valid_string {
        format!("\x1b[{code_string}")
    } else if osc && param_is_valid_string {
        // Operating system command aka osc  ESC ] <- note the right brace, not left brace for osc
        // OCS's need to end with either:
        // bel '\x07' char
        // string terminator aka st '\\' char
        format!("\x1b]{code_string}")
    } else if param_is_valid_string {
        // parse hex colors like #00FF00
        if code_string.starts_with('#') {
            match nu_color_config::color_from_hex(&code_string) {
                Ok(color) => match color {
                    Some(c) => c.prefix().to_string(),
                    None => Color::White.prefix().to_string(),
                },
                Err(err) => {
                    return Err(ShellError::Generic(GenericError::new(
                        "error parsing hex color",
                        format!("{err}"),
                        code.span(),
                    )));
                }
            }
        } else {
            match str_to_ansi(&code_string) {
                Some(c) => c,
                None => {
                    return Err(ShellError::TypeMismatch {
                        err_message: String::from("Unknown ansi code"),
                        span: code.span(),
                    });
                }
            }
        }
    } else {
        let span = code.span();
        // This is a record that should look like
        // { fg: "#ff0000" bg: "#00ff00" attr: bli }
        let record = code.into_record()?;
        // create a NuStyle to parse the information into
        let mut nu_style = nu_color_config::NuStyle {
            fg: None,
            bg: None,
            attr: None,
        };
        // Iterate and populate NuStyle with real values
        for (k, v) in record {
            match k.as_str() {
                "fg" => nu_style.fg = Some(v.coerce_into_string()?),
                "bg" => nu_style.bg = Some(v.coerce_into_string()?),
                "attr" => nu_style.attr = Some(process_attr_value(v)?),
                _ => {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: format!(
                            "unknown ANSI format key: expected one of ['fg', 'bg', 'attr'], found '{k}'"
                        ),
                        span,
                    });
                }
            }
        }
        // Now create a nu_ansi_term::Style from the NuStyle
        let style = nu_color_config::parse_nustyle(nu_style)?;
        // Return the prefix string. The prefix is the Ansi String. The suffix would be 0m, reset/stop coloring.
        style.prefix().to_string()
    };
    Ok(output)
}

pub fn str_to_ansi(s: &str) -> Option<String> {
    CODE_MAP.get(s).map(|x| String::from(*x))
}

fn generate_ansi_code_list(
    signals: Signals,
    call_span: Span,
    use_ansi_coloring: bool,
) -> PipelineData {
    CODE_LIST
        .iter()
        .enumerate()
        .map(move |(i, ansi_code)| {
            let name = Value::string(ansi_code.long_name, call_span);
            let short_name = Value::string(ansi_code.short_name.unwrap_or(""), call_span);
            let code = Value::string(ansi_code.code.replace('\u{1b}', "\\e"), call_span);

            let record = if use_ansi_coloring {
                // The first 409 items in the ansi array are previewable
                let preview = if i < 409 {
                    Value::string(
                        format!("\u{1b}[0m{}NUSHELL\u{1b}[0m", ansi_code.code),
                        call_span,
                    )
                } else {
                    Value::string("\u{1b}[0m", call_span)
                };

                record! {
                    "name" => name,
                    "preview" => preview,
                    "short_name" => short_name,
                    "code" => code,
                }
            } else {
                record! {
                    "name" => name,
                    "short_name" => short_name,
                    "code" => code,
                }
            };

            Value::record(record, call_span)
        })
        .into_pipeline_data(call_span, signals.clone())
}

fn build_ansi_hashmap(v: &[AnsiCode]) -> HashMap<&'static str, &'static str> {
    let mut result = HashMap::with_capacity(v.len() * 2);
    for code in v {
        if let Some(sn) = code.short_name {
            result.insert(sn, code.code);
        }
        result.insert(code.long_name, code.code);
    }
    result
}

#[cfg(test)]
mod tests {
    use crate::strings::ansi::ansi_::{Ansi, CODE_LIST};
    use nu_test_support::prelude::*;
    use rstest::rstest;
    use std::collections::HashSet;

    #[test]
    fn examples_work_as_expected() -> Result {
        test().examples(Ansi)
    }

    #[test]
    fn no_duplicate_short_names() {
        let mut seen = HashSet::new();
        let mut duplicates = Vec::new();

        for ansi in CODE_LIST.iter() {
            if let Some(name) = ansi.short_name
                && !seen.insert(name)
            {
                duplicates.push(name);
            }
        }

        assert!(
            duplicates.is_empty(),
            "Duplicate short_names found: {duplicates:?}"
        );
    }

    #[test]
    fn no_duplicate_long_names() {
        let mut seen = HashSet::new();
        let mut duplicates = Vec::new();

        for ansi in CODE_LIST.iter() {
            let name = ansi.long_name;
            if !seen.insert(name) {
                duplicates.push(name);
            }
        }

        assert!(
            duplicates.is_empty(),
            "Duplicate long_names found: {duplicates:?}"
        );
    }

    #[rstest]
    #[case::single_attribute_code(
        "ansi --escape { fg: \"#0000ff\" attr: b }",
        "\x1b[1;38;2;0;0;255m"
    )]
    #[case::single_attribute_name(
        "ansi --escape { fg: \"#0000ff\" attr: underline }",
        "\x1b[4;38;2;0;0;255m"
    )]
    #[case::different_field_order(
        "ansi --escape { attr: b fg: \"#0000ff\" }",
        "\x1b[1;38;2;0;0;255m"
    )]
    #[case::foreground_background_and_attribute(
        "ansi --escape { bg: \"#ff0000\" attr: b fg: \"#0000ff\" }",
        "\x1b[1;48;2;255;0;0;38;2;0;0;255m"
    )]
    fn test_attr_field_parsing(#[case] code: &str, #[case] expected: &str) -> Result {
        test().run(code).expect_value_eq(expected)
    }

    #[rstest]
    #[case::comma_separated_string(
        "ansi --escape { fg: \"#0000ff\" attr: \"b,underline\" }",
        "Invalid ANSI attribute format",
        Some(
            "Use attr: [code1, code2] or attr: [name1, name2] instead of comma-separated strings."
        )
    )]
    #[case::invalid_attribute(
        "ansi --escape { fg: \"#0000ff\" attr: invalid }",
        "Invalid ANSI attribute name",
        Some(
            "Valid names are: bold, italic, underline, strike, dimmed, reverse, hidden, blink, normal"
        )
    )]
    fn test_attr_field_rejection(
        #[case] code: &str,
        #[case] expected_error: &str,
        #[case] expected_help: Option<&str>,
    ) -> Result {
        let err = test().run(code).expect_shell_error()?;

        let ShellError::Generic(err) = err else {
            panic!("expected generic error, got {err:?}");
        };

        assert_eq!(err.error, expected_error);
        assert_eq!(err.help.as_deref(), expected_help);

        Ok(())
    }
}
