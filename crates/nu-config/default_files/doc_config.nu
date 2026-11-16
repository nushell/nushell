# Nushell Config File Documentation
#
# Warning: This file is intended for documentation purposes only and
# is not intended to be used as an actual configuration file as-is.
#
# version = "0.117.1"
#
# A `config.nu` file is used to override default Nushell settings,
# define (or import) custom commands, or run any other startup tasks.
# See https://www.nushell.sh/book/configuration.html
#
# Nushell sets "sensible defaults" for most configuration settings, so
# the user's `config.nu` only needs to override these defaults if
# desired.
#
# This file serves as simple "in-shell" documentation for these
# settings, or you can view a more complete discussion online at:
# https://nushell.sh/book/configuration
#
# You can pretty-print and page this file using:
# config nu --doc | nu-highlight | less -R

# $env.config
# -----------
# The $env.config environment variable is a record containing most Nushell
# configuration settings. Keep in mind that, as a record, setting it to a
# new record will remove any keys which aren't in the new record. Nushell
# will then automatically merge in the internal defaults for missing keys.
#
# The same holds true for keys in the $env.config which are also records
# or lists.
#
# For this reason, settings are typically changed by updating the value of
# a particular key. Merging a new config record is also possible. See the
# Configuration chapter of the book for more information.

# ------------------------
# History-related Settings
# ------------------------

# history.file_format (string): The format used for the command history file.
# "sqlite": Store history in an SQLite database with additional context (timestamps, etc.).
# "plaintext": Store one command per line without additional context.
# Note: This option is read once at startup. Changing it from the REPL
# (e.g. `$env.config.history.file_format = "..."`) will produce an error -
# set it in your `config.nu`, via `--config`, or via env, then restart Nushell.
# Default: "plaintext"
$env.config.history.file_format = "plaintext"

# history.max_size (int): Maximum number of entries allowed in the history.
# After exceeding this value, the oldest history items will be removed.
# Note: This option is read once at startup. Changing it from the REPL
# (e.g. `$env.config.history.max_size = ...`) will produce an error -
# set it in your `config.nu`, via `--config`, or via env, then restart Nushell.
# Default: 100_000
$env.config.history.max_size = 100_000

# history.sync_on_enter (bool): Whether the history file is updated after each command.
# true: Write to history file after each command is entered.
# false: Only write history when the shell exits.
# Note: This setting only affects plaintext history; SQLite history always syncs.
# Default: true
$env.config.history.sync_on_enter = true

# history.isolation (bool): Controls history isolation between shell sessions.
# true: New history from other currently-open Nushell sessions is not seen
# when scrolling through history (Up/Down keys).
# false: All commands from other sessions are mixed with the current shell's history.
# Note: Only applies to SQLite-backed history. Older history items are always shown.
# Note: This option is read once at startup. Changing it from the REPL
# (e.g. `$env.config.history.isolation = ...`) will produce an error -
# set it in your `config.nu`, via `--config`, or via env, then restart Nushell.
# Default: false
$env.config.history.isolation = false

# history.path (string): Path to the history file.
# If not set, Nushell will use the default location.
# You can also provide a custom path for your history file.
# Note: This option is read once at startup. Changing it from the REPL
# (e.g. `$env.config.history.path = "..."`) will produce an error -
# set it in your `config.nu`, via `--config`, or via env, then restart Nushell.
# Examples:
# Use a custom location (e.g., in your home directory):
$env.config.history.path = "~/custom/my-history.txt"

# Default behavior:
# If not set (null), Nushell stores history in the default config directory.
# If set to a directory, the appropriate file name (e.g., history.txt) is used.
# If set to a filename only, the file will be stored in $nu.default-config-dir.

# history.ignore_space_prefixed (bool): Whether commands starting with leading whitespace are saved to history.
# true: Commands starting with one or more spaces or tabs will NOT be saved.
# false: All commands are saved, including those with any amount of leading whitespace.
# Default: true
$env.config.history.ignore_space_prefixed = true

# ----------------------
# Miscellaneous Settings
# ----------------------

# show_banner (bool|string): Control the welcome banner at startup.
# true | "full": Show the full banner including Ellie.
# "short": Show abbreviated banner with just startup time.
# false | "none": Don't show any banner.
# Default: true
$env.config.show_banner = true

# rm.always_trash (bool): Controls default behavior of the rm command.
# true: rm behaves as if --trash/-t is specified (move to system trash).
# false: rm behaves as if --permanent/-p is specified (permanent delete).
# Note: Explicit --trash or --permanent flags always override this setting.
# Note: Requires host OS trashcan support.
# Default: false
$env.config.rm.always_trash = false

# recursion_limit (int): Maximum depth of nested custom command and closure calls.
# Each call to a custom command or closure (`do`, `each`, `where`, hooks, etc.) adds one level.
# Prevents infinite recursion from crashing Nushell by generating an error when exceeded.
# Must be greater than 1.
# Default: 50
$env.config.recursion_limit = 50

# max_last_result_size (filesize): Max memory for `$ans.last`, the interactive last-result cache.
# Positive values store pipeline results; `0b` disables it by default and omits the field.
# `$ans.exit_code`, `$ans.duration`, and `$ans.command` always update with the last REPL command.
# Results larger than the limit are truncated; bare `$ans` / `$ans.*` refresh metadata without overwriting `.last`.
# Empty Enter and auto-cd do not update `$ans`; bare externals keep the TTY for interactive tools.
# The name `ans` is reserved and cannot be rebound with `let`.
# Default: 0b
$env.config.max_last_result_size = 0b

# auto_cd_implicit (bool): Gives precedence to auto-cd when command string is
# an existing directory path.
# false: A relative (e.g.  './dirname') or absolute path is required to auto-cd.
# true: If the command string matches a subdirectory in the current directory
# (e.g. 'src'), auto-cd will be triggered without needing './' or '/'.
$env.config.auto_cd_implicit = false

# ------------------
# Clipboard Settings
# ------------------

# clip.resident_mode (bool): Use a background process for clipboard operations on Linux.
# true: Serves clipboard content in a background process for clipboard functionality (Linux-only).
# false: Just sets the clipboard value and forgets.
# Default: true (on Linux), false (otherwise)
$env.config.clip.resident_mode = ($nu.os-info.name == linux)

# clip.default_raw (bool): Controls whether `clip` copies raw content by default.
# true: `clip` will copy content as raw bytes by default.
# false: `clip` will attempt to convert content to a string before copying.
# This can be overridden with the `--raw` flag on the `clip` command.
# Default: false
$env.config.clip.default_raw = false

# ---------------------------
# Commandline Editor Settings
# ---------------------------

# edit_mode (string): Sets the editing behavior of Reedline.
# "emacs": Use Emacs-style keybindings (default).
# "vi": Use Vi-style keybindings with normal and insert modes.
# "helix": Use Helix-style selection-first keybindings with normal, select, and
#          insert modes.
# Default: "emacs"
$env.config.edit_mode = "emacs"

# buffer_editor (string|list|null): Command to edit the current line buffer with Ctrl+O.
# null: Uses $env.VISUAL, then $env.EDITOR, then falls back to default.
# string: Command name to invoke (e.g., "vim", "nano", "code --wait").
# list: Command with arguments as a list (e.g., ["vim", "-p"]).
# Default: null
$env.config.buffer_editor = null

# Arguments support {file}, {line}, and {col} placeholders, e.g. ["hx", "{file}:{line}:{col}"].
# Positions are one-based; `config nu` and `config env` use line 1, column 1.
# The file path is appended unless an argument contains {file} or is the exact path.
#
# Example: Setting buffer_editor with arguments as a list:
# $env.config.buffer_editor = ["emacsclient", "-s", "light", "-t"]

# cursor_shape.emacs (string): Cursor shape when in emacs edit mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# "inherit" skips setting cursor shape and uses the current terminal setting.
# Default: "inherit"
$env.config.cursor_shape.emacs = "inherit"

# cursor_shape.vi_insert (string): Cursor shape when in vi insert mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# Default: "inherit"
$env.config.cursor_shape.vi_insert = "inherit"

# cursor_shape.vi_normal (string): Cursor shape when in vi normal mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# Default: "inherit"
$env.config.cursor_shape.vi_normal = "inherit"

# cursor_shape.vi_visual (string): Cursor shape when in vi visual mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# "inherit" follows `cursor_shape.vi_normal`, so a config that only sets that one keeps its shape in visual mode.
# Default: "inherit"
$env.config.cursor_shape.vi_visual = "inherit"

# cursor_shape.helix_normal (string): Cursor shape when in helix normal mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# Default: "inherit"
$env.config.cursor_shape.helix_normal = "inherit"

# cursor_shape.helix_select (string): Cursor shape when in helix select mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# Default: "inherit"
$env.config.cursor_shape.helix_select = "inherit"

# cursor_shape.helix_insert (string): Cursor shape when in helix insert mode.
# One of: "block", "underscore", "line", "blink_block", "blink_underscore", "blink_line", or "inherit".
# Default: "inherit"
$env.config.cursor_shape.helix_insert = "inherit"

# auto_pairs.enable (bool): Automatically insert the closing character when an opening character
# from auto_pairs.pairs is typed. It is not inserted inside strings or comments, right after a
# letter or digit, or in front of other text. auto_pairs.also allows pairs in those places.
# Note: When bracketed_paste is off or unsupported (e.g. on Windows), pasted text is auto-paired too.
# Default: false
$env.config.auto_pairs.enable = false

# auto_pairs.pairs (list): Pairs to auto-pair, each a string of its opening and closing characters.
# Pairs in auto_pairs.also that are not listed here have no effect, and a warning is shown.
# Default: ["()" "[]" "{}" '""' "''" "``"]
$env.config.auto_pairs.pairs = ["()" "[]" "{}" '""' "''" "``"]

# auto_pairs.also.in_string (list): Pairs from auto_pairs.pairs to also auto-pair inside strings.
# Default: []
$env.config.auto_pairs.also.in_string = []

# auto_pairs.also.in_comment (list): Pairs from auto_pairs.pairs to also auto-pair inside comments.
# Default: []
$env.config.auto_pairs.also.in_comment = []

# auto_pairs.also.after_word (list): Pairs from auto_pairs.pairs to also auto-pair right after
# a letter or digit.
# Default: []
$env.config.auto_pairs.also.after_word = []

# auto_pairs.also.before_text (list): Pairs from auto_pairs.pairs to also auto-pair in front of
# other text. Whitespace, a quote inside a string, and the closing character of a pair from
# auto_pairs.pairs with two different characters (like `)`) do not count as other text.
# Default: []
$env.config.auto_pairs.also.before_text = []

# Example: Auto-pair brackets, but not quotes, inside strings and comments:
# $env.config.auto_pairs.also.in_string = ["()" "[]" "{}"]
# $env.config.auto_pairs.also.in_comment = ["()" "[]" "{}"]

# --------------------
# Completions Behavior
# --------------------

# show_hints (bool): Enable or disable inline hints for completions and history.
# true: Show hints as you type.
# false: Don't show hints.
# Default: true
$env.config.show_hints = true

# hinter.closure (closure|null): Custom hint closure.
# Closure input: one record argument {|ctx| ... } where
#   $ctx.line (string): current line buffer
#   $ctx.pos (int): current cursor position
#   $ctx.cwd (string): current working directory
# Return:
#   string -> hint suffix to render and accept
#   record -> {hint: string, next_token?: string} for custom token splitting
#   null   -> no hint (equivalent to "")
# Any closure error or unsupported return type yields no hint.
# To use the built-in hinter instead, set hinter.closure = null in config.
# This closure runs frequently while typing, so keep it lightweight.
# External commands run detached from the terminal, but can still receive input
# from a pipeline. Their uncaptured output is discarded. `print` still writes to
# the screen. `input`, `input list`, `input listen` and `term query` return an
# error, which yields no hint unless caught.
# Default: null
$env.config.hinter.closure = null

# Example:
# $env.config.hinter.closure = {|ctx|
#   let last = (history | last 1 | get command_line? | get 0?)
#   if $last == null or not ($last | str starts-with $ctx.line) {
#     null
#   } else {
#     ($last | str substring ($ctx.line | str length)..)
#   }
# }

# status_line (record): A line under the one being edited that comments on it
# as you type. It is hidden in history search and erased when the line runs.
# It is drawn in `color_config.status_line` with errors in
# `color_config.status_line_error`, or plain when `use_ansi_coloring` is false.
# status_line.enable (bool): Show the status line at all. false turns off every
# part below.
# Default: true
$env.config.status_line.enable = true

# status_line.errors (bool): Draw in red what is wrong with the line, unless the
# cursor is still typing it or the line is unfinished, as with an open `{`, and
# say what is wrong while the cursor is on it. A line that `use`s a module not
# loaded yet is not checked, since the module loads only when the line runs.
# Default: true
$env.config.status_line.errors = true

# status_line.signature (bool): Say what is still to come at the cursor: the
# parameter being typed and those after it. In a row condition, how many rows
# it lets through; in a closure and after a `|`, what is handed on.
# Default: true
$env.config.status_line.signature = true

# status_line.type (bool): Show the type the pipeline at the cursor outputs, as
# far as the parser can infer it, where nothing else is being said (`any`,
# `nothing` and a choice of types are not shown).
# Default: true
$env.config.status_line.type = true

# status_line.preview (bool): Show the value of a line built only from const
# commands, such as `"a,b" | split row "," | str uppercase`. A preview that takes
# longer than 25ms to compute is interrupted and not shown.
# Default: true
$env.config.status_line.preview = true

# completions.algorithm (string): The algorithm used for matching completions.
# "fuzzy": Match the typed characters in order anywhere in the candidate, and rank the matches:
#   an exact name first, then names that start with the text, then the rest by how well the
#   characters line up (word starts count more), shorter names first. A file name is matched on
#   its last component, and dotfiles come last unless the text starts with a dot. When nothing
#   matches, a name that is one typo away (four or more typed characters) is offered instead.
#   Text with spaces, like `git ch`, matches word by word: every word but the last must be the
#   start of a word of the candidate.
# "prefix": Match from the beginning of the text.
# "substring": Deprecated, read as "fuzzy".
# Default: "fuzzy"
$env.config.completions.algorithm = "fuzzy"

# completions.sort (string): How completion results are sorted.
# "smart": Sort order depends on the algorithm setting. With nothing typed yet, a custom
#   completer's suggestions keep the order it gave them (recent branches first, say), unless it
#   returned `options: {sort: true}`; the history lifts what was used lately and often to the front,
#   in the order zoxide would rank it (a use in the last hour counts four times, in the last day
#   twice, in the last week half, and older a quarter). An argument counts most for the command it
#   was given to, and in the directory it was used in; with `cd`, so do the directories visited.
# "alphabetical": Always sort alphabetically.
# In "smart" mode: prefix uses alphabetical; fuzzy uses match score.
# Default: "smart"
$env.config.completions.sort = "smart"

# completions.case_sensitive (bool): Enable case-sensitive completions.
# true: Completions are case-sensitive.
# false: Completions are case-insensitive.
# Default: false
$env.config.completions.case_sensitive = false

# completions.quick (bool): Controls auto-selection of single completion results.
# true: Auto-select the completion when only one option remains.
# false: Always require explicit selection.
# Default: true
$env.config.completions.quick = true

# completions.partial (bool): Controls partial completion behavior.
# true: Partially complete up to the longest common prefix.
# false: Do not partially complete.
# Default: true
$env.config.completions.partial = true

# Example: If a directory contains only "forage", "food", and "forest",
# typing "ls " and pressing Tab will partially complete the first matching letters.
# If the directory also includes "faster", only "f" would be partially completed.

# completions.passive (bool): Show completions as you type, before any Tab.
# true: The best candidates for the word being typed show under the word, with
# nothing selected, so Enter still runs the line. Tab selects; Esc hides them
# until the next word. A single candidate is drawn in the line, underlined.
# false: Completions show only after Tab.
# Default: true
$env.config.completions.passive = true

# completions.opening (bool): Put in what the line can only go on with once a space
# is typed, with the cursor where the writing goes on: the closure of `each `, the
# `= ` of `let x `, the `in ` of `for x `, the parameters of `def foo `. Backspace
# takes it back, and typing a `-` or what it starts with goes where it was.
# Default: true
$env.config.completions.opening = true

# completions.examples (string): How the examples of a command's help show in its preview.
# "folded": Behind the preview, a `▸ 5 examples` label on its frame; the key that cycles
#           previews unfolds them, and Alt+Down walks through them to take one.
# "shown":  Unfolded from the start, under the rest of the preview.
# "off":    Never. A preview holds no examples, and nothing in it can be taken.
# Default: "folded"
$env.config.completions.examples = "folded"

# completions.persistent_menus: no longer has any effect. Completions stay
# open while the line is edited.

# completions.use_ls_colors (bool): Apply LS_COLORS to file/path completions.
# true: Use LS_COLORS for styling file completions.
# false: Don't use LS_COLORS.
# Default: true
$env.config.completions.use_ls_colors = true

# completions.cache_size (int): How many answers of custom completers to remember.
# Completion remembers what is slow to find out, by what was asked and not by the text typed,
# so typing more of a word, or deleting from it, ranks what is known again instead of finding it
# out again:
#   - the programs on PATH, until a directory of PATH is modified;
#   - the entries of a directory, until it is modified;
#   - what a parameter completer returned (`x: string@comp`), for the same text before the word.
#     Only a completer that declares no `token`, `place` or `buffer` input is remembered, since
#     one that is handed the word can answer differently for each, and an `@interactive` one is
#     never remembered. An answer is reused for 30 seconds at most. A completer whose answer
#     depends on state outside that key returns `{completions: $items, options: {cache: false}}`
#     to be asked again on later prompts. Plugin dynamic completions are never remembered.
# It is shared across prompts. Remembered completer answers are discarded when PATH, the working
# directory, the set of commands, or `$env.config` changes. The setting is the number of them
# kept: least-recently-used ones are dropped when the limit is reached.
# 0: Remember nothing; every request finds everything out again.
# Default: 100
$env.config.completions.cache_size = 100

# --------------------
# External Completions
# --------------------

# completions.external.enable (bool): Enable searching for external commands on PATH.
# true: Include external commands in completions.
# false: Disable for performance if PATH includes slow filesystems.
# Default: true
$env.config.completions.external.enable = true

# completions.external.max_results (int): Maximum external commands retrieved from PATH.
# Has no effect if external.enable is false.
# Default: 100
$env.config.completions.external.max_results = 100

# completions.external.completer (closure|record|null): Custom closure for argument
# completions. Usually set to call a third-party completion system like Carapace.
#
# A completer's input is overloaded on the parameters it declares: it is handed exactly the
# fields it names, and nothing it did not ask for (order does not matter; an unrecognized name
# receives nothing). The three it can ask for:
#   token: record    the token being completed, as {text, kind, span}
#   place: record    where in the line that is: `cursor` (a byte offset) and `target`
#                    ({start, end}, the range a suggestion replaces), plus the resolution
#                    (`kind`, plus `flag`/`index`, and `shape`, the declared type, where a
#                    value is completed). Read `target` rather than `token.span`:
#                    they differ wherever a completion spans several tokens, such as a
#                    multiword command head or a cell path. `arguments` is a record of the
#                    other arguments of the call, those known before it runs, by the
#                    parameter they bind: a positional by its name (the rest parameter as a
#                    list), a flag by its long name (its short name if it has only that), as
#                    `true` for a switch and else its value. A value is evaluated as a
#                    constant where it can be, else it is its source text. The argument being
#                    completed is not among them. `command` is the token list of the
#                    command being completed -- the element the cursor is in, plus `""` for a
#                    fresh empty argument slot. Unlike `buffer`, it is the command after a
#                    pipe, inside a closure, or after a `;`, so `$place.command.0` is the
#                    command name a completer like Carapace needs. `input` is what is
#                    piped into that command: `{type}` (`nothing` where nothing is), and
#                    for a table or record, `columns` as a table of `{name, type}`.
#   buffer: string   the whole command line up to the cursor, across pipes and closures, for
#                    completers that need more than the current token. `std/util structure`
#                    turns it into a {text, kind, span} table. Prefer it over calling
#                    `commandline` from inside a completer: `buffer` is always the line being
#                    completed, whereas `commandline` reads editor state and can come back
#                    empty depending on how completion was triggered (e.g. after a `;`).
# `commandline complete --input` returns all three at once, for inspecting a completer.
# A completer never sees text past the cursor.
#
# Returns a list of suggestions (a string, or a record of {value, description?, style?, preview?,
# help?, span?, extra?, display_override?, append_whitespace?}) or a record of {options,
# completions}. External/command-wide completers are not filtered by default; parameter
# completers are. See `options.filter` and `options.cache` above. `display` is read as `display_override`, as carapace
# writes it.
#
# A suggestion replaces the whole word at the cursor, the part after the cursor too: taking
# `size` in `si|ze` makes `size`. Once taken, a space follows it if `append_whitespace` says so.
# Left out, a space follows a value that finishes an argument, and none follows a directory or a
# value ending in `/`, `@`, `=`, `:`, `.` or `,`, after which more is typed. A value that ends in
# a space, as carapace's do, has the space taken off and given back as the one that follows it,
# so that it is never doubled.
#
# A completer can say something of the line in a record {completions: [...], message: "..."}: why
# it has nothing to offer, or what is wrong with what was typed and what was meant (a host
# misspelt, a path given to ssh that scp would take). The hint line shows the message, dim, where a
# description would go, while no suggestion is selected. A completer that fails says so the same way, and so does
# a delegated source (see `paths` below) that raises an error with `error make {msg: "..."}`.
# `debug complete` reports the message too.
#
# The completion panel is a small frame under the word being completed, one row for each
# suggestion, its value coloured as the line will colour it once it is taken (from the
# `shape_*` styles of `color_config`, and `LS_COLORS` for paths). Paths that are all in one
# directory name it once, in the frame's top edge. A lone suggestion that is already what the
# line holds is not shown. Nothing is selected until Tab or an arrow selects it; the description
# of the selected suggestion goes on the hint line, after the status line.
#
# Tab takes a lone suggestion, types what several share (with `completions.quick` and
# `completions.partial` on), and otherwise selects one without changing the line; Enter takes
# it. A command that takes only a closure, such as `each`, opens one once taken: `each { | }`,
# the cursor in its body, and `reduce {|it, acc| | }` names its parameters as its examples do.
#
# Selecting a suggestion pops its preview out of the frame to the right, and Alt+P unfolds and
# hides previews. A long preview scrolls with Alt+Up and Alt+Down or the mouse wheel over it;
# its top edge says how many rows are above. A command previews its examples; one that takes
# nothing but what is piped into it, such as `first`, `length` or `str upcase`, previews what it
# gives for the line before it, with its examples folded behind, when that line only reads (see
# the data a completion reads, below). A directory previews its entries, a file its metadata and
# its start (a json, toml, yaml, csv, tsv or nuon file as a table), and a variable or environment
# variable its value.
#
# What a command takes is the status line's, not the preview's: while a command is selected the
# hint line gives its parameters before its description. The status line never repeats what is
# written right above it: it is drawn under the word it is about, tied to it with a `╰`, and starts
# at the parameter the cursor is at, its type inside the brackets, with what it is for after the
# parameters still to come: `╰ <find: string> <replace> ...(rest)   The pattern to find.`. A choice
# of types reads `glob | string`. A word that is a flag says what its value takes, and the rest of
# a list of arguments says nothing, being for the same as the first. In a closure it says what the
# closure is given, `╰ $in  name  type  size`, and after a `|` what is handed on, `╰ table  name
# type  size`. In a row condition it says how many rows pass as you write it, `╰ 12 of 31 rows`,
# dimmed while the condition does not run yet. Types take the colour of
# `color_config.status_line_type`, a muted sage unless it is set; on a row too short for all of it,
# what the parameter is for goes first, then the parameters farthest from it, each run a `…`.
#
# While a suggestion is selected, or is the only one, what taking it would write shows dim at the
# cursor: the rest of the word, the space after it, `@` after a user, or the closure `each`
# opens, with a gap in its underline where the cursor will land. The line itself changes only
# when it is taken. Suggestions that would leave the line as it is show nothing.
#
# What is wrong with the line is drawn in red where it is, once the cursor has left it: a word
# from another language in a condition (`=`, `&&`, `<>`), a column the rows do not have, an operand
# its operator cannot work on, each of a chain of comparisons. A command that only reads, as the
# completions read data, is run in the background on what is piped into it, and what fails there
# is marked too, before Enter: `ls | first 4kb`. While the cursor is on what is wrong, the status
# line says what it is and what was meant: `crgo is no command: cargo?`.
#
# A row condition is completed by what comes next, however far it is chained: a column, the
# operators its type has, the values it holds, then `and`, `or` and `xor`. A number takes the units
# its column can have (`1` → `1kb`, `1mb`), and a date what it is usually compared with
# (`(date now) - 1day`), with how many rows each lets through. What another language writes is
# offered as what nushell writes: `= → ==`, `&& → and`, `1 kb → 1kb`.
#
# A record is completed by what says what its keys are: the records beside it in a list, the
# record its parameter declares, what the value it is assigned to already holds, the rows flowing
# in, and for `merge` the columns it merges with. A key takes its `: ` with it. A word the line
# already gave a command, a column in `select name ⌶` or a flag, is not offered to it again.
#
# Two lines say two things, and are drawn so that it is clear which. The status line is about
# the line: it is tied to the word it is about by a `╰`, under that word, in the status colour.
# Under a `|` it says what the pipe hands on (`╰ table<name, size>`), under a closure's `{` what
# the closure is given (`╰ $in: record<name, size>`), under a condition how many rows pass, and
# at an argument what it takes. The hint line is about the suggestion selected: its description in
# italics, and what its mark means (`≈ from data`, `↻ cached`). While a suggestion is walked
# through the status steps aside and the hint takes its place, so the list sits right under the
# text. Types always take one colour, in both. A table's columns are named in brackets and never
# listed with their values: values show for a suggestion, in its preview, and a hover over a word
# shows the help of what the word is, and what a command gives only when that is short.
#
# A suggestion that is alone is not a menu of one. It is drawn after the cursor: the rest of the
# word, dim and underlined, or, for one that replaces what was written, a correction or a fuzzy
# match, `crgo → cargo` in dim italics, or `= → ==` after the line when the word is behind the
# cursor. Tab takes it, as it does the one highlighted, and the history hint, when there is one,
# stays what Ctrl+Y takes.
#
# A history hint is only offered while it is still true: a path it names has to exist, and the
# next word has to be one its completer still offers, so a deleted branch is not offered again.
#
# A correction is offered alone and reads as one: `crgo → cargo`, `echohello → echo hello`. An
# alias that only renames a command is offered as that command, the alias beside it
# (`build  b`), and subcommands of one command name it once, in the frame's top edge.
#
# A command's examples come first that take what is piped in and write the flags already
# written. Alt+Down reaches each example of a preview in turn, and Enter or Tab takes it over the
# command at the cursor, from the command on when something is piped into it; a click takes one
# too. A column of what is piped in previews what its cells hold: how many rows hold each value
# when there are few kinds, else the lowest, middle and highest, or a few of them. A setting of
# `$env.config` or an environment variable the shell documents is described by its documentation.
#
# In the normal modes of vi and helix nothing is offered to insert. The panel shows instead what
# the line gives through the command under the cursor, when it only reads, and the preview of
# what is under the cursor folded behind it: a command's examples, the most like what is written
# first, a path's contents, a variable's value. Alt+Up/Alt+Down and the wheel scroll it.
#
# A preview's help, the examples that go with what it previews, is a part of its own under a
# rule that names it, folded until Alt+P unfolds it. Beside the list a preview runs as far down
# as the list does, or as the screen has room for, so that opening one does not move the line.
#
# previewers (record): what previews each kind of suggestion in place of the shell's own preview,
# by the kind's name as `debug complete` gives it (`file`, `directory`, `command`, `flag`,
# `value`, `variable`, `cell-path`), or for a command its kind of command (`external`). Each is a
# closure given {value, display, kind, description, path, width} (`path` absolute for a file or a
# directory) that returns text, a list of lines, or a value to draw as a table; `null` leaves the
# shell's preview. A completer's own `preview` comes first.
#   $env.config.completions.previewers = {
#     file: {|item| bat --color=always --style=plain --line-range :200 $item.path }
#   }
#
# What was typed wrong is answered where it is typed: a misspelt name or flag is offered as the
# one meant (`gti` → `git`, `--hepl` → `--help`), and a word that runs a command on into its
# argument as the two with a space between (`cdcrates/` → `cd crates/`, `checkoutmain` →
# `checkout main`). Letters that only occur scattered through a name are not offered beside a
# name that reads as meant. Behind the cursor, the status line says what was meant:
# `ls has no flag --hepl: --help?`.
#
# A suggestion record may carry fields of its own beside those: {value: main, updated: 2hr,
# remote: origin}. The completion panel draws them as dim columns after the value, one column
# for each name, in the order the names first appear in the list.
# (A name that is close to a field of the list above, like `descripton`, is reported in the log,
# and still drawn as a column.)
#
# A record may also carry a `preview`: a value, which is drawn as a table, or a closure that
# returns one, called only once the suggestion is selected.
#   {value: main, description: "the default branch", preview: {|| git log -3 --format=%s | lines}}
#
# A preview folds. Alt+P cycles it: folded, unfolded, hidden, folded. What shows folded is the
# `preview`; what shows once it is unfolded is the `help`, a value or a closure like `preview`
# (called with it), and the description past its first line, which the hint line does not show.
# The label in the frame's bottom edge says there is more: `▸` folded, `▾` unfolded. A
# suggestion with no `help` and a one-line description has nothing to unfold, and Alt+P only
# hides it.
#   {value: main, description: "the default branch", help: "Protected: pushes need review."}
#
# A command previews its examples (the result shown as a table where one is known), the types
# it takes and returns, and its parameters, and never what the hint line has: its usage and the
# first line of its description. The examples of a `def` or `extern` are its `@example`
# attributes, whose code may hold `<placeholders>`, underlined in the preview; completing with
# the cursor on one completes the argument it stands for, and replaces it whole. An external
# with no `extern` of its own takes the examples of its tldr page from the cache of tealdeer,
# tlrc or another client, if that has been filled (`tldr --update`); no client is run and
# nothing is fetched.
#   @example "Create and switch to a new branch" "git checkout -b <branch_name>"
#   export extern "git checkout" [ ... ]
# Which examples go with a flag or parameter is read from their code, or said with `--for`: the
# flags and parameters an example is about, which then shows only where they are typed.
#   @example "Track a remote branch" "git checkout --track origin/<branch>" --for [--track]
#
# A completer can also hand part of the line to the shell's own completion by returning
# {delegate: {from: <int>}}: "complete the line from byte offset `from` as a command line of
# its own". `from` is relative to the `buffer` the completer was given. The answer replaces the
# bytes the user typed, as if that part of the line had been typed alone, so a command that runs
# another command needs no more than this:
#   {|buffer| {delegate: {from: (($buffer | str index-of ' ' --utf-8-bytes) + 1)}}}
# which completes `run git ch<tab>` as `git ch`. Once such a rest of the arguments has begun,
# a word like a flag is the delegated command's, not the wrapper's: `ssh host ls -<tab>` offers
# what `ls` takes.
# The delegated line is completed like any other: its first word names a program on PATH (a
# Nushell command of the same name does not take its place), and its arguments go to this same
# completer, or to files. Optional fields of the record swap the machine the line is for:
#   paths: closure     {|dir| ...} returns the entry names in `dir` -- directories end in `/`,
#                      and `dir` is `.` when none is typed -- in place of the local filesystem
#                      for the paths in the delegated line.
#   commands: closure  {|| ...} returns command names in place of those on PATH, for the
#                      first word of the delegated line.
# A line for another machine is not completed by this completer, nor by the files of this one.
# What `paths` and `commands` return is kept for about 30 seconds, by the closure (with the
# values it captured) and what it was called with, so typing on does not ask the machine again.
# More fields say how `from` is read:
#   inside: string     the quote (`'`, `"` or a backtick) of the string `from` is inside of, as in
#                      `ssh host 'cat f`, where `from` is the byte after the quote. Names are then
#                      inserted escaped for the other machine's shell and for that string.
#   path: bool         `from` starts one path of the other machine (`scp host:dir/f`), not a
#                      command line. `paths` lists its directories.
# A `from` that is negative, past the end of the line, or inside a character declines, as
# `null` does. Delegations nest (the delegated line can delegate again) up to a fixed depth.
# The same wrapping is built in for sudo, doas, env, nice, nohup, time, timeout, watch, xargs
# and exec: `sudo -u root git ch<tab>` completes `git ch` as its own line.
#
# A completer can ask for a list the shell holds itself by returning {builtin: <name>}, which
# is narrowed and ranked as the shell's own lists are. The names are `users` and `groups` (the
# people first, the system's accounts once the typed text starts like one), `owner` (`user:group`,
# as `chown` takes it), `processes` (ids, found by name too), `process-names` and
# `env-assignments` (`NAME=` for each variable):
#   def "nu-complete groups" [] { {builtin: groups} }
#   export extern "chgrp" [group: string@"nu-complete groups", ...files: path]
# `use std/completions` provides `ssh-hosts`, an `ssh` extern that delegates its remote command
# through ssh, and a `delegate` helper that builds the record.
# Default: null
$env.config.completions.external.completer = null

# Example: A simplified Carapace completer (use the official one from Carapace docs).
# It reads `$place.command`, so the command being completed is the first token even after a
# pipe, inside a closure, or after a `;`:
# $env.config.completions.external.completer = {|place|
#   carapace $place.command.0 nushell ...$place.command | from json
# }
# An external completer that only lists files (every value, without its trailing space, is a path
# that exists) is answered by the shell's own file completion instead, which matches fuzzily, colors
# and previews them. One that lists anything else besides is used as it is.
#
# Example: branch off the resolved cursor instead of re-parsing the line, by declaring
# only the `place` it needs:
# $env.config.completions.external.completer = {|place|
#   if $place.kind == "flag-value" and $place.flag == "base" {
#     git branch | lines | str trim
#   }
# }
#
# Example: inspect the parsed tokens of the line the cursor is on:
# use std/util
# def line-tokens [buffer] {
#   util structure $buffer  # -> [{text, kind, span}, ...]
# }
#
# A `def`-based completer (attached with `@complete` or to a parameter with `@`) can carry
# the `@interactive` attribute to run on the line-editor thread with the terminal to itself,
# so it can drive a picker like `fzf` or `input list`:
# @interactive
# def pick-file [token: record] { ls | get name | to text | ^fzf --query $token.text | lines }
# Every other completer runs on a background worker instead: non-blocking, and cached.
#
# `external.completer` is a plain closure, which cannot carry an attribute. To make it run
# inline (the picker-driving case), have it call an `@interactive` command: interactivity is
# seen through the closure to that command, so there is no separate switch. The command
# usually reads `$place.command` to feed the command being completed to its picker:
# @interactive
# def carapace-fzf [place] {
#   carapace $place.command.0 nushell ...$place.command | from json | get value | to text | ^fzf | lines
# }
# $env.config.completions.external.completer = {|place| carapace-fzf $place }
# A closure that does not reach an `@interactive` command stays on the background worker:
# non-blocking, and cached.

# --------------------
# Terminal Integration
# --------------------
# Nushell can output escape codes to enable advanced features in Terminal Emulators.
# Disable features not supported by your terminal or if there are conflicts.

# use_kitty_protocol (bool): Enable the Kitty keyboard enhancement protocol.
# Supported by Kitty, WezTerm, and other terminals. Enables additional keybindings
# (e.g., Ctrl+I and Tab can be mapped separately).
# Default: false
$env.config.use_kitty_protocol = false

# shell_integration.osc2 (bool): Set terminal window/tab title to current directory and command.
# Abbreviates home directory with ~.
# Default: true
$env.config.shell_integration.osc2 = true

# shell_integration.osc7 (bool): Report current directory to terminal using OSC 7.
# Enables opening new tabs/windows in the same directory.
# Default: true (false on Windows)
$env.config.shell_integration.osc7 = ($nu.os-info.name != windows)

# shell_integration.osc8 (bool): Generate clickable links in `ls` output.
# Terminal can launch files in associated applications.
# Default: true
$env.config.shell_integration.osc8 = true

# shell_integration.osc9_9 (bool): Enable OSC 9;9 support (ConEmu/Windows Terminal feature).
# Alternative to OSC 7 for communicating current path.
# Default: false (true on Windows)
$env.config.shell_integration.osc9_9 = ($nu.os-info.name == windows)

# shell_integration.osc133 (bool): Enable OSC 133 support for shell semantic zones.
# Reports prompt location and command exit status to terminal.
# Enables features like collapsible output, prompt-to-prompt scrolling, click-to-cursor
# and selecting menu entries by clicking.
# Default: true
$env.config.shell_integration.osc133 = true

# shell_integration.osc633 (bool): Enable OSC 633 support (VS Code extension to OSC 133).
# Provides additional shell integration for VS Code's integrated terminal.
# Default: true
$env.config.shell_integration.osc633 = true

# shell_integration.reset_application_mode (bool): Send ESC[?1l to terminal.
# Keeps cursor key modes in sync between local terminal and remote SSH host.
# Default: true
$env.config.shell_integration.reset_application_mode = true

# bracketed_paste (bool): Enable bracketed-paste mode.
# Allows pasting multiple lines without immediate execution.
# When disabled, each pasted line executes as received.
# Note: Not currently supported on Windows.
# Default: true
$env.config.bracketed_paste = true

# use_ansi_coloring ("auto"|bool): Control ANSI coloring in Nushell output.
# "auto": Determine based on FORCE_COLOR, NO_COLOR, CLICOLOR, TERM="dumb" env vars, or if stdout is a terminal.
# true: Always enable ANSI coloring.
# false: Disable ANSI coloring (use default foreground only).
# Note: Does not affect the `ansi` command.
# Default: "auto"
$env.config.use_ansi_coloring = "auto"

# ----------------------
# Error Display Settings
# ----------------------

# error_style (string): One of "fancy", "plain", "short" or "nested"
# Plain: Display plain-text errors for screen-readers
# Fancy: Display errors using line-drawing characters to point to the span in which the
#        problem occurred.
# Short: Display errors as concise, single-line messages similar to classic shells.
# Nested: Same as Fancy but with nesting for related errors.
$env.config.error_style = "fancy"

# display_errors.exit_code (bool): Show Nushell error when external command returns non-zero.
# true: Display Nushell error message for non-zero exit codes.
# false: Only show the error output from the external command itself.
# Note: Core dump errors are always shown; SIGPIPE never triggers an error.
# Default: false
$env.config.display_errors.exit_code = false

# display_errors.termination_signal (bool): Show error when child process is terminated by signal.
# true: Display Nushell error on signal termination.
# false: Don't show error for signal termination.
# Default: true
$env.config.display_errors.termination_signal = true

# error_lines (int):
# Sets the number of context lines in the error output. Must be a positive integer.
$env.config.error_lines = 1

# -------------
# Table Display
# -------------

# footer_mode (string|int): When to display table footers with column names.
# "always": Always show footer.
# "never": Never show footer.
# "auto": Show when table would scroll the header off screen.
# (int): Show when row count meets or exceeds this value.
# Default: 25
$env.config.footer_mode = 25

# table.mode (string): Visual border style for tables.
# One of: "rounded", "basic", "compact", "compact_double", "light", "thin",
# "with_love", "reinforced", "heavy", "none", "psql", "markdown", "dots",
# "restructured", "ascii_rounded", "basic_compact", "single", "double",
# "frameless".
# Can be overridden with `| table --theme/-t`.
# Default: "rounded"
$env.config.table.mode = "rounded"

# table.index_mode (string): When to show the index (#) column.
# "always": Always show index column.
# "never": Never show index column.
# "auto": Show only when an explicit "index" column exists.
# Can be overridden with `| table --index/-i`.
# Default: "always"
$env.config.table.index_mode = "always"

# table.show_empty (bool): Display placeholder for empty tables/lists.
# true: Show "empty list" or "empty record" message.
# false: Display nothing for empty values.
# Default: true
$env.config.table.show_empty = true

# table.padding.left (int): Spaces to pad on the left of cell values.
# Default: 1
$env.config.table.padding.left = 1

# table.padding.right (int): Spaces to pad on the right of cell values.
# Default: 1
$env.config.table.padding.right = 1

# table.trim (record): How cells narrower than their text are fitted. A table that
# does not fit shows as many columns as fit with each at least 10 characters wide (or
# its natural width when less), shrinks the widest first, and drops the rest behind a
# trailing `...` column (which is not truncating_suffix).
# wrapping: wrap cells that do not fit onto extra lines.
# truncating: keep one line per row and cut cells that do not fit with truncating_suffix.
# wrapping_try_keep_words (bool): Prefer wrapping on word boundaries.
# truncating_suffix (string): Marker appended to a cut cell (truncating only).
# Default: { methodology: "wrapping", wrapping_try_keep_words: true }
$env.config.table.trim = {methodology: "wrapping", wrapping_try_keep_words: true}

# $env.config.table.trim = { methodology: "truncating", truncating_suffix: "..." }

# table.header_on_separator (bool): Display column headers on table border.
# true: Headers appear embedded in top/bottom border, unless a visible header has
#   characters wider or narrower than one column (CJK, emoji, a newline): then the
#   headers keep their own row. Columns stay at least as wide as their header.
# false: Headers in their own row with separator below.
# Default: false
$env.config.table.header_on_separator = false

# table.striped (bool): Draw every other row on a background of its own.
# true: The second row of a table, then every other one, gets a background of its
#   own. Its color is `color_config.row_stripe_alt`, or one made from a "#rrggbb"
#   `color_config.row_stripe_bg`: a little lighter than a dark one, a little
#   darker than a light one (see `table.stripe_blend`). If you use a named
#   color, like "blue", for `row_stripe_bg`, you must set `row_stripe_alt` also.
#   There are no stripes when neither is set.
# false: Every row has the same background.
# Applies to `table` and `explore`, not to `table --collapse` or the markup modes.
# Default: false
$env.config.table.striped = false

# To have stripes follow the background of the terminal, ask for it when nushell
# starts, with `terminal-background` of the standard library. It returns nothing
# from a terminal that does not tell (or over ssh to Windows), which leaves
# tables without stripes. Keys typed before the terminal answers are lost, and
# where nothing answers at all, as in a pty with no terminal behind it, startup
# waits until Ctrl+C.
# use std/config terminal-background
# if $nu.is-interactive and $env.config.table.striped {
#     let background = terminal-background
#     if $background != null { $env.config.color_config.row_stripe_bg = $background }
# }

# table.stripe_blend (float): Strength of the stripes made from `color_config.row_stripe_bg`.
# How much white (into a dark color) or black (into a light one) is blended into a
# "#rrggbb" `color_config.row_stripe_bg`, from 0.0 to 1.0: 0.0 is no stripe, 1.0
# is plain white or black.
# Not used when `color_config.row_stripe_alt` is set.
# Default: 0.08
$env.config.table.stripe_blend = 0.08

# table.abbreviated_row_count (int|null): Abbreviate large tables.
# (int): Show first N and last N rows with ellipsis.
# null: Show all rows.
# Can be overridden with `| table --abbreviated/-a`.
# Default: null
$env.config.table.abbreviated_row_count = null

# table.footer_inheritance (bool): Footer behavior in nested tables.
# true: If nested table shows footer, parent also shows footer.
# false: Apply footer_mode rules independently to parent.
# Default: false
$env.config.table.footer_inheritance = false

# table.missing_value_symbol (string): Symbol displayed for missing values.
# Default: "❎"
$env.config.table.missing_value_symbol = "❎"

# table.batch_duration (duration): Time to wait before showing streaming batch.
# Longer durations collect more data before display.
# Default: 1sec
$env.config.table.batch_duration = 1sec

# table.stream_page_size (int): Maximum items in a streaming batch.
# Use `collect` to gather entire stream into one table.
# Default: 1000
$env.config.table.stream_page_size = 1000

# ----------------
# Datetime Display
# ----------------

# datetime_format.table (string|null): Format for datetime in structured data.
# null: Humanize the value (e.g., "now", "a day ago").
# string: Format string (see `into datetime --list` for specifiers).
# Default: null
$env.config.datetime_format.table = null

# datetime_format.normal (string|null): Format for datetime as raw output.
# null: Humanize the value.
# string: Format string for display.
# Default: null
$env.config.datetime_format.normal = null

# ----------------
# Filesize Display
# ----------------

# filesize.unit (string): Unit for displaying file sizes.
# "metric": Auto-scale with metric prefixes (kB, MB, GB).
# "binary": Auto-scale with binary prefixes (KiB, MiB, GiB).
# Fixed: "B", "kB", "KB", "MB", "MiB", "GB", "GiB", "TB", "TiB", "PB", "PiB", "EB", "EiB".
# Default: "metric"
$env.config.filesize.unit = "metric"

# filesize.show_unit (bool): Whether to display the unit suffix.
# Useful to disable when using a fixed unit to avoid repetition.
# Default: true
$env.config.filesize.show_unit = true

# filesize.precision (int|null): Decimal places for file sizes.
# null: Show all significant digits.
# (int): Round to this many decimal places.
# Default: 1
$env.config.filesize.precision = 1

# ---------------------
# Miscellaneous Display
# ---------------------

# float_precision (int): Decimal places for float values in structured output.
# Default: 2
$env.config.float_precision = 2

# duration_max_unit (string): Largest unit when displaying durations.
# Durations are decomposed from this unit downward. A smaller value excludes
# larger units from the output (e.g., "day" shows 365day instead of
# 52wk 1day for one year).
# Options: "wk", "day", "hr", "min", "sec", "ms", "us", "ns".
# Default: "wk"
$env.config.duration_max_unit = "wk"

# ls.use_ls_colors (bool): Apply LS_COLORS to filenames in `ls` output.
# true: Use LS_COLORS environment variable for styling.
# false: Use color_config string style.
# Default: true
$env.config.ls.use_ls_colors = true

# ls.clickable_links (bool): Generate clickable links in `ls` output.
# Note: This is now controlled by shell_integration.osc8.
# Default: true
$env.config.ls.clickable_links = true

# ------
# Prompt
# ------
# Everything the interactive prompt is built from. The line reads
# left prompt, then the indicator for the line editor's current mode, with
# the right prompt flushed to the other edge.
#
# prompt.left and prompt.right accept a string, used verbatim, or a closure,
# evaluated once per prompt. The indicators are plain strings: which one is
# shown depends on the editor mode, so unlike the prompt itself they cannot be
# derived inside a closure.
#
# The legacy $env.PROMPT_COMMAND, $env.PROMPT_COMMAND_RIGHT,
# $env.PROMPT_INDICATOR, $env.PROMPT_INDICATOR_VI_INSERT,
# $env.PROMPT_INDICATOR_VI_NORMAL and $env.PROMPT_MULTILINE_INDICATOR
# variables still take precedence when set, but are deprecated. Copies
# inherited from a parent shell are ignored, and input --reedline reads only
# $env.config.prompt.
#
# Indicators are colored by the line editor. To style one yourself, include
# the escape codes in the value, e.g. $"(ansi light_red)> ". Like the prompt,
# an indicator can be a closure, evaluated once per prompt.

# prompt.left (string|closure|null): The main prompt.
# null falls back to nushell's built-in prompt, the working directory.
# Default: a closure showing the current directory. Read it with
# view source $env.config.prompt.left
# and build on it by keeping a reference:
# let default_left = $env.config.prompt.left
# $env.config.prompt.left = {|| $"[(do $default_left)] " }
# $env.config.prompt.left = {|| $"(pwd) " }

# prompt.right (string|closure|null): The right-aligned prompt.
# null falls back to nushell's built-in right prompt, a clock.
# Default: a closure showing the time and last exit code.
# $env.config.prompt.right = {|| date now | format date "%d-%a %r" }

# prompt.indicator (string|closure): Shown in emacs mode and whenever no edit
# mode applies.
# Default: "> "
$env.config.prompt.indicator = "> "
# Turn it red after a failed command:
# $env.config.prompt.indicator = {||
#     if $env.LAST_EXIT_CODE == 0 { "> " } else { $"(ansi red)> (ansi reset)" }
# }

# prompt.vi_insert (string|closure): Shown in vi insert mode.
# Default: "> "
$env.config.prompt.vi_insert = "> "

# prompt.vi_normal (string|closure): Shown in vi normal mode.
# Default: ": "
$env.config.prompt.vi_normal = ": "

# prompt.vi_visual (string|closure): Shown in vi visual mode.
# Note: This key has no environment variable equivalent.
# Default: "+ "
$env.config.prompt.vi_visual = "+ "

# prompt.multiline (string|closure): Shown on continuation lines of a multiline entry.
# Default: "::: "
$env.config.prompt.multiline = "::: "

# prompt.render_right_on_last_line (bool): Right prompt position with a
# multi-line left prompt.
# true: Right prompt appears on the last line of the left prompt.
# false: Right prompt appears on the first line.
# Renamed from $env.config.render_right_prompt_on_last_line. Assigning the old
# name still sets this key, but it can no longer be read back.
# Default: false
$env.config.prompt.render_right_on_last_line = false

# The transient prompt replaces the real one in scrollback once a line is
# submitted, which is useful for condensing a multi-line prompt into something
# compact. Every key below mirrors one above.
#
# Setting a key to null keeps whatever the live prompt showed, so only the
# segments worth condensing need spelling out. The two keys defaulting to ""
# below used to be environment variables seeded at startup, which meant
# `hide-env TRANSIENT_PROMPT_COMMAND_RIGHT` was how you got the live value
# back. Nothing is seeded any more, so set the key to null instead.
#
# The legacy $env.TRANSIENT_PROMPT_COMMAND,
# $env.TRANSIENT_PROMPT_COMMAND_RIGHT, $env.TRANSIENT_PROMPT_INDICATOR,
# $env.TRANSIENT_PROMPT_INDICATOR_VI_INSERT,
# $env.TRANSIENT_PROMPT_INDICATOR_VI_NORMAL and
# $env.TRANSIENT_PROMPT_MULTILINE_INDICATOR variables still take precedence
# when set, but are deprecated. Copies of
# $env.TRANSIENT_PROMPT_COMMAND_RIGHT and
# $env.TRANSIENT_PROMPT_MULTILINE_INDICATOR inherited from a parent shell are
# ignored, as they always were. The other four are inherited.

# prompt.transient.left (string|closure|null): Replaces prompt.left.
# Default: null
$env.config.prompt.transient.left = null

# prompt.transient.right (string|closure|null): Replaces prompt.right.
# Unlike the others this defaults to empty rather than null: a right prompt is
# usually a timestamp, which is noise once the line has been submitted.
# Default: ""
$env.config.prompt.transient.right = ""

# prompt.transient.indicator (string|closure|null): Replaces prompt.indicator.
# Default: null
$env.config.prompt.transient.indicator = null

# prompt.transient.vi_insert (string|closure|null): Replaces prompt.vi_insert.
# Default: null
$env.config.prompt.transient.vi_insert = null

# prompt.transient.vi_normal (string|closure|null): Replaces prompt.vi_normal.
# Default: null
$env.config.prompt.transient.vi_normal = null

# prompt.transient.vi_visual (string|closure|null): Replaces prompt.vi_visual.
# Note: This key has no environment variable equivalent.
# Default: null
$env.config.prompt.transient.vi_visual = null

# prompt.transient.multiline (string|closure|null): Replaces prompt.multiline.
# Unlike the others this defaults to empty rather than null: dropping the
# continuation marker keeps submitted multiline entries copyable out of
# scrollback.
# Default: ""
$env.config.prompt.transient.multiline = ""

# -----
# Hooks
# -----
# Hooks run code at specific shell events.
# Most accept a string (code), closure, or list of strings/closures.
# An error inside a hook, caught or not, sets $env.LAST_EXIT_CODE: the prompt sees it after a
# pre_prompt or env_change hook, and a display_output hook's error counts as the line's code.
# See https://www.nushell.sh/book/hooks for details.

# hooks.pre_prompt (list): Hook(s) to run before each prompt is displayed.
# Default: []
$env.config.hooks.pre_prompt = []

# hooks.pre_execution (list): Hook(s) to run after Enter, before command execution.
# Default: []
$env.config.hooks.pre_execution = []

# hooks.env_change (record): Hooks to run when environment variables change.
# Keys are environment variable names; values are lists of hooks.
# Default: {}
$env.config.hooks.env_change = {}

# Example: Run a hook when PWD changes:
# $env.config.hooks.env_change = {
#     PWD: [{|before, after| print $"Changed from ($before) to ($after)" }]
# }

# hooks.display_output (string|closure|null): Process output before display.
# WARNING: A malformed hook can suppress all Nushell output.
# Reset with empty string or null if needed.
# Default: "if (term size).columns >= 100 { table -e } else { table }"
$env.config.hooks.display_output = "if (term size).columns >= 100 { table -e } else { table }"

# hooks.command_not_found (closure|list|null): Hook when a command is not found.
# Can suggest packages or provide custom error handling.
# Default: null
$env.config.hooks.command_not_found = null

# -----------
# Keybindings
# -----------

# keybindings (list): Keybindings for Reedline.
# Each keybinding is a record with: name, modifier, keycode, mode, and event.
# See https://www.nushell.sh/book/line_editor.html#keybindings for details.
#
# Default: Nushell menu keybindings (Tab completion, Ctrl-r history menu, F1 help,
# etc.). Inspect with `$env.config.keybindings`. Reedline's base emacs/vi maps are
# still applied underneath and are listed by `keybindings default`.
#
# Assigning this list replaces it, defaults included, so add bindings with
# `++=` to keep the defaults. Assigning only your own entries turns off Tab and
# Shift+Tab completion, Ctrl+Space, F1 help, Ctrl+X and Ctrl+Z paging and the
# Ctrl+R history menu, since the keys that open the menus are in this list.
# Reedline's own base maps are not, so movement and editing keep working.
# Like any list it is stored as written, and reedline applies the entries in
# order on top of its own base maps. When several entries bind the same modifier
# and keycode in the same mode, the last one wins. The `name` is only a label
# and plays no part in that.
#
# The modifier, keycode and mode of every entry are checked when the list is
# assigned. If one can't be read, the assignment is an error and the list stays
# as it was, like any other setting that can't be read. Other fields in the same
# record still apply, but in config.nu the lines after it don't run. The `event`
# is checked when the prompt is built.
#
# To remove a binding you added, assign the list without it:
# $env.config.keybindings = $env.config.keybindings | where name != my_binding
# To unbind a key that reedline itself binds, add an entry for it with
# `event: null`. To tidy up exact repeats, keep the last of each (the fields are
# compared as written, so `emacs` and `[emacs]` count as different):
# $env.config.keybindings = $env.config.keybindings | reverse | uniq-by modifier keycode mode | reverse
# Assign `[]` to clear the whole list. To get the defaults back in a running shell
# (these are the entries nushell adds, not reedline's own base bindings, which
# `keybindings default` lists):
# $env.config.keybindings = (config default).keybindings
# A config that is sourced again, for example by a reload binding, adds its `++=`
# entries each time. To keep the list from growing, assign the defaults first and
# append after, so the list is built from the same start every time:
# $env.config.keybindings = (config default).keybindings
# $env.config.keybindings ++= [...]

# Example: Add Alt+. keybinding to insert the last token from previous command:
# $env.config.keybindings ++= [
#   {
#     name: insert_last_token
#     modifier: alt
#     keycode: char_.
#     mode: [emacs vi_normal vi_insert]
#     event: [
#       { edit: InsertString, value: "!$" }
#       { send: Enter }
#     ]
#   }
# ]

# Example: Bind Ctrl+g to leave insert mode. `SwitchMode` names the mode to land
# in, with the same names `mode` takes above. It only reaches the modes of the
# editor `edit_mode` selects and reports itself inapplicable elsewhere, so
# `until` hands the key on and one binding covers both editors:
# $env.config.keybindings ++= [
#   {
#     name: leave_insert_mode
#     modifier: control
#     keycode: char_g
#     mode: [vi_insert helix_insert]
#     event: {
#       until: [
#         { send: SwitchMode, mode: vi_normal }
#         { send: SwitchMode, mode: helix_normal }
#       ]
#     }
#   }
# ]
# A `SwitchMode` into the mode already active does nothing and reports itself
# inapplicable, so an `until` list of `vi_normal` then `vi_insert` toggles
# between the two.
# The older `ViChangeMode` (mode: "normal", "insert" or "visual") and
# `HelixChangeMode` (mode: "normal", "insert" or "select") still parse and mean
# the same as the `SwitchMode` above. An unknown mode name is a config error.

# -------------
# Abbreviations
# -------------

# abbreviations (record): User-defined abbreviations for Reedline.
# Each element is a string pair that defines an abbreviation and its
# corresponding expansion.
# See https://www.nushell.sh/book/line_editor.html#abbreviations for details.
# Default: {}
$env.config.abbreviations = {}

# Example: add abbreviations for common commands:
# $env.config.abbreviations = {
#   gs: "git status",
#   ll: "ls -l",
#   ptop: "ps | compact cpu | sort-by -r cpu | first 10"
# }

# -----
# Menus
# -----

# menus (list): Menu configurations for Reedline.
# Menus are typically activated via keybindings.
# See https://www.nushell.sh/book/line_editor.html#menus for details.
#
# The completion panel is a framed list at the word being completed, with a preview of the
# selected item flowing out of its right edge. Tab types what the matches share, then moves a
# highlight over the first one without touching the line; Enter takes the highlighted item, Esc
# drops the highlight and then closes the panel. While it is open the mouse selects (a click on
# the highlighted row takes it), the wheel moves the highlight, and a click elsewhere closes it.
# A menu's `marker` is kept for old configs and no longer shown.
#
# Each menu must declare its input behavior with one of:
#   input_mode: "diff", "cursor_prefix", or "full_buffer" -- what text the
#     menu source receives ("diff": only text typed since the menu opened,
#     "cursor_prefix": the buffer up to the cursor, "full_buffer": the whole
#     buffer)
#   only_buffer_difference (legacy): true is equivalent to input_mode "diff",
#     false to "cursor_prefix"
# input_mode supersedes only_buffer_difference when both are set.
#
# Menus may also set output_mode: "suggested_span", "full_buffer", or
# "extend_to_end" -- how an accepted suggestion replaces the buffer.
# Unset is equivalent to "suggested_span".
#
# List-layout menus accept description_position: "before" or "after" in their
# `type` record, controlling whether an entry's description is shown before or
# after its value. Unset keeps reedline's default.
#
# A menu's `source` receives the same inputs as every completer, bound by the parameters it
# declares, in place of the old `{|buffer, position|}` pair -- see
# completions.external.completer above. A source that used to write
# `$buffer | split row ' ' | last` now declares `{|token|}` and reads `$token.text`, and one
# that needs the whole line declares `{|buffer|}` the same way a completer does.
# It returns what a completer returns, so one source can serve as either; the `options` of a
# {completions, options} record name engine behaviour a menu has no say in and are ignored.
#
# Default: completion_menu, ide_completion_menu, history_menu, help_menu.
# Inspect with `$env.config.menus`. Assigning this list replaces it, defaults
# included, so add menus with `++=`. Assigning only your own menus removes the
# defaults, which also turns off Tab completion. Like any list it is stored as
# written, and reedline registers the menus in order: when several share a
# `name`, the last one wins, so `++=` with a default's name overrides that
# default. The `type.layout`, `input_mode` (or `only_buffer_difference`) and
# `output_mode` of every menu are checked when the list is assigned. If one can't
# be read, the assignment is an error and the list stays as it was. The fields
# that belong to one layout, such as `columns` or `page_size`, are checked when
# the prompt is built. To drop the ones a later menu overrides:
# $env.config.menus = $env.config.menus | uniq-by name --keep-last
# To get the defaults back in a running shell, which is also how a config that is
# sourced again starts from the same list every time:
# $env.config.menus = (config default).menus

# Example: Custom completion menu configuration:
# $env.config.menus ++= [{
#     name: completion_menu
#     only_buffer_difference: false
#     marker: "| "
#     type: {
#         layout: columnar
#         columns: 4
#         col_width: 20
#         col_padding: 2
#     }
#     style: {
#         text: green
#         selected_text: green_reverse
#         description_text: yellow
#     }
# }]

# Example: The same menu using input/output modes instead of the legacy flag:
# $env.config.menus ++= [{
#     name: completion_menu
#     input_mode: cursor_prefix
#     output_mode: suggested_span
#     marker: "| "
#     type: {
#         layout: columnar
#         columns: 4
#         col_width: 20
#         col_padding: 2
#     }
#     style: {
#         text: green
#         selected_text: green_reverse
#         description_text: yellow
#     }
# }]

# Example: A list menu placing descriptions after each entry:
# $env.config.menus ++= [{
#     name: history_menu
#     input_mode: diff
#     marker: "? "
#     type: {
#         layout: list
#         page_size: 10
#         description_position: after
#     }
#     style: {
#         text: green
#         selected_text: green_reverse
#         description_text: yellow
#     }
# }]

# -------
# Plugins
# -------

# plugins (record): Per-plugin configuration.
# Keys must match registered plugin names.
# See https://www.nushell.sh/contributor-book/plugins.html#plugin-configuration
# Default: {}
$env.config.plugins = {}

# plugin_gc.default.enabled (bool): Enable plugin garbage collection.
# true: Stop inactive plugins automatically.
# false: Keep plugins running until shell exits.
# Default: true
$env.config.plugin_gc.default.enabled = true

# plugin_gc.default.stop_after (duration): Time to wait before stopping inactive plugins.
# Default: 10sec
$env.config.plugin_gc.default.stop_after = 10sec

# plugin_gc.plugins (record): Per-plugin garbage collection overrides.
# Keys are plugin names; values are records with enabled and/or stop_after.
# Default: {}
$env.config.plugin_gc.plugins = {}

# Example: Disable garbage collection for a specific plugin:
# $env.config.plugin_gc.plugins = {
#   gstat: {
#     enabled: false
#   }
# }

# -------------------------------------
# Themes/Colors and Syntax Highlighting
# -------------------------------------
# For more information on defining custom themes, see
# https://www.nushell.sh/book/coloring_and_theming.html
#
# Use and/or contribute to the theme collection at
# https://github.com/nushell/nu_scripts/tree/main/themes
#
# Note that this is usually set through a theme provided by a record in a custom command. For
# instance, the standard library contains two "starter" theme commands: "dark-theme" and
# "light-theme". For example:
# use std/config dark-theme
# $env.config.color_config = (dark-theme)
#
# Or, individual color settings can be configured or overridden.
#
# Values can be one of:
# - A color name such as "red" (see `ansi -l` for a list)
# - A color RGB value in the form of "#C4C9C6"
# - A record including:
#   * `fg` (color)
#   * `bg` (color)
#   * `attr`: a string with one or more of:
#     - 'n': normal
#     - 'b': bold
#     - 'u': underline
#     - 'r': reverse
#     - 'i': italics
#     - 'd': dimmed
#
# foreground, background, and cursor colors are not handled by Nushell, but can be used by
# custom-commands such as `theme` from the nu_scripts repository. That `theme` command can be
# used to set the terminal foreground, background, and cursor colors.
# $env.config.color_config.foreground
# $env.config.color_config.background
# $env.config.color_config.cursor

# highlight_resolved_externals (bool): Style confirmed external commands differently.
# true: Apply shape_external_resolved color to commands found on PATH.
# false: Apply shape_external to all externals based on parsing position.
# Default: false
$env.config.highlight_resolved_externals = false

# color_config (record): Styling for shapes, types, and UI elements.
# Values can be: color names, RGB values (#RRGGBB), or records with fg, bg, attr keys.
# attr can include: 'n' (normal), 'b' (bold), 'u' (underline), 'r' (reverse), 'i' (italics), 'd' (dimmed).
# Default: full theme in Rust `Config::default()` — inspect with `$env.config.color_config`
# (also under `nu -n`). Assigning a whole record replaces the map; prefer nested field updates.
# $env.config.color_config = {}

# Example: Using a theme from the standard library:
# use std/config dark-theme
# $env.config.color_config = (dark-theme)

# color_config.foreground: Terminal foreground color (for custom theme commands).
# Default: null
$env.config.color_config.foreground = null

# color_config.background: Terminal background color (for custom theme commands).
# Default: null
$env.config.color_config.background = null

# color_config.cursor: Terminal cursor color (for custom theme commands).
# Default: null
$env.config.color_config.cursor = null

# ---------------------------
# Syntax Highlighting (Shapes)
# ---------------------------
# shape_* settings style elements on the commandline based on their parsed "shape".
# Shapes are identified by Nushell's parser as you type.
# Default styles live in Rust `Config::default().color_config` (see `$env.config.color_config`).

# color_config.shape_string: Style for string values.
# Applies to quoted strings, barewords, record keys, declared string arguments.
# Default: green
$env.config.color_config.shape_string = "green"

# color_config.shape_string_interpolation: Style for string interpolation ($"..." or $'...').
# Applies to the delimiters; inner expressions use their own shapes.
# Default: cyan_bold
$env.config.color_config.shape_string_interpolation = "cyan_bold"

# color_config.shape_raw_string: Style for raw string literals (r#'...'#).
# Default: light_purple
$env.config.color_config.shape_raw_string = "light_purple"

# color_config.shape_filesize: Style for filesize literals (e.g., 10kb), number and unit alike.
# Default: "#d7875f"
$env.config.color_config.shape_filesize = "#d7875f"

# color_config.shape_duration: Style for duration literals (e.g., 5sec), number and unit alike.
# Default: "#5fafaf"
$env.config.color_config.shape_duration = "#5fafaf"

# color_config.shape_cell_path: Style for the members of a cell path (e.g., "name" and "0" in `$x.name.0`).
# Default: "#87afd7"
$env.config.color_config.shape_cell_path = "#87afd7"

# color_config.shape_type: Style for types in signatures (e.g., "int" and "string" in `oneof<int, string>`).
# The commas and angle brackets between them use shape_operator.
# Default: "#87af87"
$env.config.color_config.shape_type = "#87af87"

# color_config.shape_record: Style for record literal braces {}.
# Keys and values use their individual shapes.
# Default: cyan_bold
$env.config.color_config.shape_record = "cyan_bold"

# color_config.shape_list: Style for list literal brackets [].
# Items use their individual shapes.
# Default: cyan_bold
$env.config.color_config.shape_list = "cyan_bold"

# color_config.shape_table: Style for table literal brackets, semicolon, separators.
# Items use their individual shapes.
# Default: blue_bold
$env.config.color_config.shape_table = "blue_bold"

# color_config.shape_bool: Style for boolean literals (true/false).
# Default: light_cyan
$env.config.color_config.shape_bool = "light_cyan"

# color_config.shape_int: Style for integer literals.
# Default: purple_bold
$env.config.color_config.shape_int = "purple_bold"

# color_config.shape_float: Style for float literals and integers in float positions.
# Default: purple_bold
$env.config.color_config.shape_float = "purple_bold"

# color_config.shape_range: Style for range literals (e.g., 1..5).
# Default: yellow_bold
$env.config.color_config.shape_range = "yellow_bold"

# color_config.shape_binary: Style for binary literals (0x[...], 0b[...], 0o[...]).
# Default: purple_bold
$env.config.color_config.shape_binary = "purple_bold"

# color_config.shape_datetime: Style for datetime literals.
# Default: cyan_bold
$env.config.color_config.shape_datetime = "cyan_bold"

# color_config.shape_custom: Style for custom values (usually from plugins).
# Default: green
$env.config.color_config.shape_custom = "green"

# color_config.shape_nothing: Style for literal null values.
# Default: light_cyan
$env.config.color_config.shape_nothing = "light_cyan"

# color_config.shape_literal: Reserved for future use.
# Default: blue
$env.config.color_config.shape_literal = "blue"

# color_config.shape_operator: Style for operators (+, -, ++, in, not-in, etc.).
# Default: yellow
$env.config.color_config.shape_operator = "yellow"

# color_config.shape_filepath: Style for path arguments to commands.
# Default: cyan
$env.config.color_config.shape_filepath = "cyan"

# color_config.shape_directory: Style for directory-only path arguments.
# Default: cyan
$env.config.color_config.shape_directory = "cyan"

# color_config.shape_globpattern: Style for glob pattern arguments (e.g., * in `ls *`).
# Default: cyan_bold
$env.config.color_config.shape_globpattern = "cyan_bold"

# color_config.shape_glob_interpolation: Deprecated.
# Default: cyan_bold
$env.config.color_config.shape_glob_interpolation = "cyan_bold"

# color_config.shape_garbage: Style for invalid or unparsable arguments.
# Also shown for unclosed expressions while typing.
# Default: { fg: default, bg: red, attr: b }
$env.config.color_config.shape_garbage = {fg: "default", bg: "red", attr: "b"}

# color_config.shape_variable: Style for variable references ($env, $a).
# Default: purple
$env.config.color_config.shape_variable = "purple"

# color_config.shape_vardecl: Style for variable declarations (e.g., "a" in `let a = 5`).
# Default: purple
$env.config.color_config.shape_vardecl = "purple"

# color_config.shape_matching_brackets: Style for matching bracket pairs when cursor is on one.
# Merged onto the bracket's base shape style (adds underline by default).
# Default: default_underline
$env.config.color_config.shape_matching_brackets = "default_underline"

# color_config.shape_pipe: Style for the pipe symbol (|) in pipelines.
# Default: purple_bold
$env.config.color_config.shape_pipe = "purple_bold"

# color_config.shape_internalcall: Style for known Nushell commands in command position.
# Default: cyan_bold
$env.config.color_config.shape_internalcall = "cyan_bold"

# color_config.shape_external: Style for tokens parsed as external commands.
# Default: cyan
$env.config.color_config.shape_external = "cyan"

# color_config.shape_external_resolved: Style for confirmed external commands on PATH.
# Requires highlight_resolved_externals to be true.
# Default: light_yellow_bold
$env.config.color_config.shape_external_resolved = "light_yellow_bold"

# color_config.shape_externalarg: Style for arguments to external commands.
# Default: green_bold
$env.config.color_config.shape_externalarg = "green_bold"

# color_config.shape_match_pattern: Style for match expression patterns (not guards).
# Default: green
$env.config.color_config.shape_match_pattern = "green"

# color_config.shape_block: Style for block curly braces.
# Default: blue_bold
$env.config.color_config.shape_block = "blue_bold"

# color_config.shape_signature: Style for command signature definitions.
# Default: green_bold
$env.config.color_config.shape_signature = "green_bold"

# color_config.shape_keyword: Style for keywords (reserved for future use).
# Default: cyan_bold
$env.config.color_config.shape_keyword = "cyan_bold"

# color_config.shape_closure: Style for closure braces and parameters.
# Default: green_bold
$env.config.color_config.shape_closure = "green_bold"

# color_config.shape_redirection: Style for redirection symbols (o>, e>|, etc.).
# Default: purple_bold
$env.config.color_config.shape_redirection = "purple_bold"

# color_config.shape_flag: Style for flags and switches (--flag, -f).
# Default: blue_bold
$env.config.color_config.shape_flag = "blue_bold"

# --------------------------
# Type Colors (Output Values)
# --------------------------
# These style *values* of a particular *type* in structured data output
# (tables, records, lists). They can accept closures for dynamic styling.
# Defaults live in Rust `Config::default().color_config` (same map as shapes).

# color_config.bool: Style for boolean values in output.
# Default: light_cyan
$env.config.color_config.bool = "light_cyan"

# Example: Dynamic boolean styling:
# $env.config.color_config.bool = {||
#   if $in { { fg: 'green' attr: 'b' } } else { { fg: 'red' } }
# }

# color_config.int: Style for integer values in output.
# Default: default
$env.config.color_config.int = "default"

# color_config.string: Style for string values in output.
# Default: default
$env.config.color_config.string = "default"

# color_config.float: Style for float values in output.
# Default: default
$env.config.color_config.float = "default"

# color_config.glob: Style for glob values in output.
# Can be a color or closure for dynamic styling.
# Default: cyan_bold
$env.config.color_config.glob = "cyan_bold"

# color_config.closure: Style for closure values in output.
# Can be a color or closure for dynamic styling.
# Note: This is for output values, different from shape_closure which is for syntax.
# Default: green_bold
$env.config.color_config.closure = "green_bold"

# color_config.binary: Style for binary values in output.
# Default: default
$env.config.color_config.binary = "default"

# color_config.binary_null_char: Style for null characters (\0) in binary hex viewer.
# Default: grey42
$env.config.color_config.binary_null_char = "grey42"

# color_config.binary_printable: Style for printable ASCII characters in binary hex viewer.
# Default: cyan_bold
$env.config.color_config.binary_printable = "cyan_bold"

# color_config.binary_whitespace: Style for whitespace ASCII characters in binary hex viewer.
# Default: green_bold
$env.config.color_config.binary_whitespace = "green_bold"

# color_config.binary_ascii_other: Style for other ASCII characters in binary hex viewer.
# Default: purple_bold
$env.config.color_config.binary_ascii_other = "purple_bold"

# color_config.binary_non_ascii: Style for non-ASCII characters in binary hex viewer.
# Default: yellow_bold
$env.config.color_config.binary_non_ascii = "yellow_bold"

# color_config.custom: Style for custom values in output.
# Default: default
$env.config.color_config.custom = "default"

# color_config.nothing: Style for null values (rarely displayed).
# Default: default
$env.config.color_config.nothing = "default"

# color_config.datetime: Style for datetime values in output.
# Default: purple
$env.config.color_config.datetime = "purple"

# color_config.filesize: Style for filesize values in output.
# Can use a closure for magnitude-based styling.
# Default: cyan
$env.config.color_config.filesize = "cyan"

# color_config.list: Style for list values (reserved, not currently used).
# Default: default
$env.config.color_config.list = "default"

# color_config.record: Style for record values (reserved, not currently used).
# Default: default
$env.config.color_config.record = "default"

# color_config.duration: Style for duration values in output.
# Default: default
$env.config.color_config.duration = "default"

# color_config.range: Style for range values in output.
# Default: default
$env.config.color_config.range = "default"

# color_config.semver: Style for semver values in output.
# Default: "cyan_bold"
$env.config.color_config.semver = "cyan_bold"

# color_config.semver-range: Style for semver-range values in output.
# Default: "cyan_bold"
$env.config.color_config.semver-range = "cyan_bold"

# color_config.cell-path: Style for cell-path values in output.
# Default: default
$env.config.color_config.cell-path = "default"

# color_config.block: Style for block values (reserved, not currently used).
# Default: default
$env.config.color_config.block = "default"

# -----------------
# UI Element Colors
# -----------------

# color_config.hints: Style for inline completion hints.
# Default: dark_gray
$env.config.color_config.hints = "dark_gray"

# color_config.status_line: Style for the REPL's status line (see
# `status_line`). The parameter being typed is drawn in it, bold and underlined,
# and the description of the selected completion that follows it in italics.
# Default: a muted steel blue (256-color 67), apart from the dark gray of
# `hints` so that the two are not taken for each other; used when not set.
$env.config.color_config.status_line = { fg: "#5f87af" }

# color_config.status_line_error: Style for an error on the REPL's status line.
# Default: red
$env.config.color_config.status_line_error = "red"

# color_config.search_result: Style for `find` command search result highlights.
# Default: { bg: red, fg: default }
$env.config.color_config.search_result = {bg: "red", fg: "default"}

# color_config.selection: Style for the line editor's visual selection,
# including the helix-mode resting cursor cell.
# Default: { attr: r } (reverse video)
$env.config.color_config.selection = {attr: "r"}

# color_config.selection_cursor: Style for the cell under the cursor inside a
# visual selection. The default { attr: n } (normal, no styling) leaves the
# cell plain so the terminal cursor stays visible even when the selection
# style would hide it; a block cursor that renders by reversing the cell turns
# the plain cell back into the flat reverse-selection look.
# Default: { attr: n }
$env.config.color_config.selection_cursor = {attr: "n"}

# color_config.header: Style for table column headers.
# Default: green_bold
$env.config.color_config.header = "green_bold"

# color_config.separator: Style for table/list/record borders.
# Default: default
$env.config.color_config.separator = "default"

# color_config.row_stripe_bg: Background of the first row and every other one,
# when `table.striped` is on. A color: a name or "#rrggbb". Give it as "#rrggbb"
# to have the color of the rows between made from it.
# Default: not set, which is the terminal's own background
# $env.config.color_config.row_stripe_bg = "#282c34"

# color_config.row_stripe_alt: Background of the rows between them, when
# `table.striped` is on. A color: a name or "#rrggbb".
# Default: not set, which is a color made with `table.stripe_blend` from
# `row_stripe_bg` when that is "#rrggbb", else the terminal's own background
# $env.config.color_config.row_stripe_alt = "#393d44"

# color_config.row_index: Style for the index (#) column in tables and lists.
# Default: green_bold
$env.config.color_config.row_index = "green_bold"

# color_config.empty: Style for empty/missing values in tables.
# Limited styling due to emoji usage.
# Default: blue
$env.config.color_config.empty = "blue"

# color_config.leading_trailing_space_bg: Style for leading/trailing whitespace in strings.
# Use { attr: n } to disable highlighting.
# Default: { attr: n }
$env.config.color_config.leading_trailing_space_bg = {attr: "n"}

# -------------
# Banner Colors
# -------------

# color_config.banner_foreground: Default text style for the startup banner.
# Default: "attr_normal"
$env.config.color_config.banner_foreground = "attr_normal"

# color_config.banner_highlight1: First highlight color for the startup banner.
# Default: "green"
$env.config.color_config.banner_highlight1 = "green"

# color_config.banner_highlight2: Second highlight color for the startup banner.
# Default: "purple"
$env.config.color_config.banner_highlight2 = "purple"

# ------------------------
# Explore Command Settings
# ------------------------
# `$env.config.explore` is read by `ExploreConfig::from_nu_config` in
# `crates/nu-explore/src/explore/config.rs`. Only the keys listed below are applied.
# Color values use the same forms as `color_config`: color names, `#RRGGBB`, or
# records `{ fg?, bg?, attr? }`.

# explore.selected_cell (color): Highlight for the currently selected table cell.
# Default: { bg: light_blue }
$env.config.explore.selected_cell = { bg: light_blue }

# explore.highlight (color): Search-result highlight in the explore pager.
# Default: { fg: black, bg: yellow }
$env.config.explore.highlight = { fg: black, bg: yellow }

# explore.status_bar_text (color): Text color of the bottom status bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.status_bar_text = { fg: "#C4C9C6" }

# explore.status_bar_background (color): Background of the bottom status bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.status_bar_background = { fg: "#1D1F21", bg: "#C4C9C6" }

# explore.command_bar_text (color): Text color of the command/search bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.command_bar_text = { fg: "#C4C9C6" }

# explore.command_bar_background (color): Background of the command/search bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.command_bar_background = { bg: "#1D1F21" }

# explore.title_bar_text (color): Text color of the top title bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.title_bar_text = { fg: white }

# explore.title_bar_background (color): Background of the top title bar.
# Default: unset (inherit terminal / theme)
# $env.config.explore.title_bar_background = { bg: blue }

# explore.status (record): Message severity styles in the status bar.
# Keys: info, success, warn, error. Each is a color value as above.
# Defaults: success { fg: black, bg: green }, error { fg: white, bg: red };
#           info and warn unset (inherit / plain).
$env.config.explore.status = {
    success: { fg: black, bg: green }
    error: { fg: white, bg: red }
    # info: {}
    # warn: {}
}

# explore.try.reactive (bool): In explore's `:try` mode, re-run the command as
# you type when true; when false, run only on submit.
# Default: false
$env.config.explore.try.reactive = false

# Full example (all supported keys):
# $env.config.explore = {
#     selected_cell: { bg: light_blue }
#     highlight: { fg: black, bg: yellow }
#     status_bar_text: { fg: "#C4C9C6" }
#     status_bar_background: { fg: "#1D1F21", bg: "#C4C9C6" }
#     command_bar_text: { fg: "#C4C9C6" }
#     command_bar_background: { bg: "#1D1F21" }
#     title_bar_text: { fg: white }
#     title_bar_background: { bg: blue }
#     status: {
#         info: {}
#         success: { fg: black, bg: green }
#         warn: {}
#         error: { fg: white, bg: red }
#     }
#     try: { reactive: false }
# }

# --------------------
# TUI Command Settings
# --------------------
# `$env.config.tui` styles the `tui` command family (`tui table`, `tui split`, `tui run`, ...).
# It is read by `Theme::from_config` in `crates/nu-tui/src/theme.rs`. Every key except
# `border_type` is a color value in the same forms as `color_config`: a color name, `#RRGGBB`,
# or `{ fg?, bg?, attr? }`. In any slot, `default` is the terminal's own color.
# When `use_ansi_coloring` is off the TUI draws without colors.

# tui.title_bar (color): The one-line title bar from `tui label --titlebar`.
# Default: { fg: white, bg: blue, attr: b }
$env.config.tui.title_bar = { fg: white, bg: blue, attr: b }

# tui.status_bar (color): The bottom status bar from `tui label --status`.
# Default: { fg: white, bg: dark_gray }
$env.config.tui.status_bar = { fg: white, bg: dark_gray }

# tui.border / tui.border_focused (color): Widget borders, and the border of the focused widget.
# Defaults: { fg: dark_gray } / { fg: cyan }
$env.config.tui.border = { fg: dark_gray }
$env.config.tui.border_focused = { fg: cyan }

# tui.border_type (string): The lines of every widget border, named like `table --theme`.
# A widget's own `--border` flag overrides it. A tui border always takes one cell, so `none`
# is an error, and so is `default`. Each name draws the closest outline of that table theme:
#   single, thin: ┌─┐ │ └─┘       rounded: ╭─╮ │ ╰─╯        double: ╔═╗ ║ ╚═╝
#   heavy: ┏━┓ ┃ ┗━┛              reinforced: ┏─┓ │ ┗─┛
#   basic, basic_compact: +-+ | +-+                  ascii_rounded: .-. | '-'
#   dots: .... : : :..:            with_love: ❤ lines, no sides
#   compact: ─ lines, no sides     compact_double: ═ lines, no sides
#   restructured: = lines, no sides                  markdown: | sides, no lines
#   frameless, light, psql: blank
# Default: "single"
$env.config.tui.border_type = "single"

# tui.selected (color): The highlighted row in tables, trees, selects, and menus.
# Default: { attr: r }
$env.config.tui.selected = { attr: r }

# tui.header (color): Table column headers.
# Default: { fg: green, attr: b }
$env.config.tui.header = { fg: green, attr: b }

# tui.muted (color): Placeholders and empty-state text.
# Default: { fg: dark_gray }
$env.config.tui.muted = { fg: dark_gray }

# tui.highlight (color): Search query text and check marks.
# Default: { fg: yellow, attr: b }
$env.config.tui.highlight = { fg: yellow, attr: b }

# tui.tab_active / tui.tab_inactive (color): Entries in the tab bar.
# Defaults: { fg: cyan, attr: bu } / { fg: dark_gray }
$env.config.tui.tab_active = { fg: cyan, attr: bu }
$env.config.tui.tab_inactive = { fg: dark_gray }

# tui.progress (color): The filled part of `tui progress`.
# Default: { fg: green }
$env.config.tui.progress = { fg: green }

# tui.button (color): `tui button` labels.
# Default: { fg: white, bg: blue }
$env.config.tui.button = { fg: white, bg: blue }

# tui.surface / tui.backdrop (color): Background fill behind widgets, and behind a `--dialog`.
# Only the fill color is used: a record's `bg`, or a bare color such as "#121216".
# `default` is the terminal's own background, which keeps text readable on light and dark
# terminals. A color gives an opaque fill, for example near-black `{ bg: "#121216" }` and
# `{ bg: "#08080c" }`. Plain text keeps the terminal's foreground, so pick a fill it reads on.
# Defaults: { bg: default } / { bg: default }
$env.config.tui.surface = { bg: default }
$env.config.tui.backdrop = { bg: default }

# ---------------------------------------------------------------------------------------
# Environment Variables
# ---------------------------------------------------------------------------------------
# The following are environment variables (not $env.config settings) that affect Nushell.

# ------
# Prompt
# ------
# PROMPT_ variables accept either a string or a closure that returns a string.

# Every PROMPT_ variable below, transient ones included, is deprecated since
# 0.118.0. They still take precedence when set, but $env.config.prompt is the
# supported way to configure the prompt. See the "Prompt" section above.
#
# None of them is seeded at startup any more, so they now exist only if you set
# one yourself. Code that *reads* a PROMPT_ variable to discover the current
# prompt has to read $env.config.prompt instead; code that *writes* one to
# install a prompt keeps working unchanged.

# PROMPT_COMMAND: Defines the primary prompt.
# Deprecated: use $env.config.prompt.left
# $env.PROMPT_COMMAND = {|| $"(pwd) " }

# PROMPT_COMMAND_RIGHT: Defines a right-aligned prompt.
# Deprecated: use $env.config.prompt.right
# $env.PROMPT_COMMAND_RIGHT = {|| date now | format date "%d-%a %r" }

# PROMPT_INDICATOR: Characters shown after PROMPT_COMMAND in emacs mode.
# Deprecated: use $env.config.prompt.indicator
# $env.PROMPT_INDICATOR = "> "

# PROMPT_INDICATOR_VI_NORMAL: Prompt indicator in vi normal mode.
# Deprecated: use $env.config.prompt.vi_normal
# $env.PROMPT_INDICATOR_VI_NORMAL = "> "

# PROMPT_INDICATOR_VI_INSERT: Prompt indicator in vi insert mode.
# Deprecated: use $env.config.prompt.vi_insert
# $env.PROMPT_INDICATOR_VI_INSERT = ": "

# PROMPT_MULTILINE_INDICATOR: Prompt indicator for multi-line commands.
# Deprecated: use $env.config.prompt.multiline
# $env.PROMPT_MULTILINE_INDICATOR = "::: "

# ----------------
# Transient Prompt
# ----------------
# Transient prompts replace the regular prompt after a command is executed.
# Useful for condensing multi-line prompts in scrollback history.

# TRANSIENT_PROMPT_COMMAND: Alternative prompt shown after command execution.
# Deprecated: use $env.config.prompt.transient.left
# $env.TRANSIENT_PROMPT_COMMAND = "🚀 "

# TRANSIENT_PROMPT_INDICATOR: Transient version of PROMPT_INDICATOR.
# Deprecated: use $env.config.prompt.transient.indicator
# $env.TRANSIENT_PROMPT_INDICATOR = ""

# TRANSIENT_PROMPT_INDICATOR_VI_INSERT: Transient version of vi insert indicator.
# Deprecated: use $env.config.prompt.transient.vi_insert
# $env.TRANSIENT_PROMPT_INDICATOR_VI_INSERT = ""

# TRANSIENT_PROMPT_INDICATOR_VI_NORMAL: Transient version of vi normal indicator.
# Deprecated: use $env.config.prompt.transient.vi_normal
# $env.TRANSIENT_PROMPT_INDICATOR_VI_NORMAL = ""

# TRANSIENT_PROMPT_MULTILINE_INDICATOR: Transient version of multiline indicator.
# Deprecated: use $env.config.prompt.transient.multiline
# $env.TRANSIENT_PROMPT_MULTILINE_INDICATOR = ""

# TRANSIENT_PROMPT_COMMAND_RIGHT: Transient version of right prompt.
# Deprecated: use $env.config.prompt.transient.right
# $env.TRANSIENT_PROMPT_COMMAND_RIGHT = ""

# Tip: Removing transient multiline indicator and right-prompt can simplify copying from terminal.

# ---------------------
# Environment Settings
# ---------------------

# CMD_DURATION_MS: Duration of the last command in milliseconds.
# At startup it is always "0823" (the day of Nushell's first release), so you can use
# `$env.CMD_DURATION_MS == "0823"` to check if you are in the first prompt/command.

# ENV_CONVERSIONS: Specifies how environment variables are converted.
# from_string: Convert from string to Nushell value on startup.
# to_string: Convert back to string when running external commands.
# Note: OS Path variable is automatically converted before env.nu loads.
$env.ENV_CONVERSIONS = {}

# Example: Convert XDG_DATA_DIRS to/from a list:
# $env.ENV_CONVERSIONS = $env.ENV_CONVERSIONS | merge {
#     "XDG_DATA_DIRS": {
#         from_string: {|s| $s | split row (char esep) | path expand --no-symlink }
#         to_string: {|v| $v | path expand --no-symlink | str join (char esep) }
#     }
# }

# NU_LIB_DIRS (const): Directories searched by `use` and `source` commands.
# Default includes <config-dir>/scripts and <data-dir>/completions.
const NU_LIB_DIRS = []

# Example: Add custom directories:
# const NU_LIB_DIRS = [
#     ($nu.default-config-dir | path join 'scripts')
#     ($nu.data-dir | path join 'completions')
# ]
# An environment variable version ($env.NU_LIB_DIRS) is searched after the constant.

# NU_PLUGIN_DIRS (const): Directories searched for plugin binaries.
# Default includes <config-dir>/plugins.
const NU_PLUGIN_DIRS = []

# Example: Add plugin directories:
# const NU_PLUGIN_DIRS = [
#     ($nu.default-config-dir | path join 'plugins')
# ]

# -----------------
# Path Manipulation
# -----------------
# The PATH/Path variable is a list that can be manipulated directly.
# It's automatically converted before config.nu loads.

# Example: Append to path:
# $env.PATH ++= [ "~/.local/bin" ]

# Example: Prepend to path:
# $env.PATH = [ "~/.local/bin" ] ++ $env.PATH

# Example: Using std library path add (prepends by default):
# use std/util "path add"
# path add "~/.local/bin"
# path add ($env.CARGO_HOME | path join "bin")

# Example: Remove duplicate directories:
# $env.PATH = ($env.PATH | uniq)
