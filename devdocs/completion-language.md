# The completion language

Nushell can only help with a command line it understands. For its own commands it knows every
parameter. For `git`, `tar`, `ffmpeg` or `kubectl` it knows only what an `extern` declaration
tells it, and a plain `extern` can only say so much: that `git checkout` takes a branch and a
`--force(-f)` switch, but not that `tar xvf` packs three options into one word, that `ssh` takes
`user@host:port`, that `-I` may be given many times, that `--color` takes a value only as
`--color=always`, or that `find -exec` runs a whole other command up to `;`.

The completion language lets an `extern` say those things. It adds no keywords: it is a set of
notations inside `extern [ … ]` and `type` declarations, plus nine attributes. Completion, syntax
highlighting, the status line, `extern --strict` checks and the LSP all read the same declaration.
A plain `extern` keeps working as it did.

This document starts from the `extern` nushell already has and adds one idea at a time, each with
an example and what it does at the prompt. [What works where](#what-works-where) sums up which
syntax belongs to `extern`, `def` and `type`. The reference, caching, loading on demand,
memory and debugging sections follow, and [For contributors](#for-contributors) covers the code.

- [What nushell already has](#what-nushell-already-has)
- [Flags, written the way the program spells them](#flags-written-the-way-the-program-spells-them)
- [The shape of one word: sequences](#the-shape-of-one-word-sequences)
- [The shape of the call](#the-shape-of-the-call)
- [Where values come from: sources](#where-values-come-from-sources)
- [Attributes](#attributes)
- [What works where](#what-works-where)
- [Reference](#reference)
- [Caching](#caching)
- [Loading completions on demand](#loading-completions-on-demand)
- [Memory](#memory)
- [Debugging](#debugging)
- [Remaining gaps](#remaining-gaps)
- [For contributors](#for-contributors)

The examples were run with `debug complete`, which completes a line the way Tab does and says
why. A `|` at the end of the line stands for the cursor:

```nu
extern grep [--color[=]: string@[always never auto], pattern: string, ...files: path]
debug complete "grep --color=|" | get shown.value
# => [always, auto, never]
```

## What nushell already has

An `extern` declares another program's arguments with the same signature syntax as a `def`:

```nu
def git-branches [] { [main dev feature/login] }

extern "git checkout" [
  branch?: string@git-branches   # the branch to switch to
  --force(-f)                    # throw away local changes
  --quiet(-q)                    # say less
]
```

At the prompt:

| Typed | Offered |
|---|---|
| `git checkout ` | `dev`, `feature/login`, `main` (from `git-branches`) |
| `git checkout -` | `--force`, `--quiet`, with the comments as descriptions |
| `git checkout -f -` | `--quiet`: a flag already given is not offered again |
| `git checkout main ` | the flags: the only positional is taken |

The parts are the ones a `def` has: `--long(-s)` flags, typed positionals (`name: T`, `name?: T`,
`...name: T`), and `@completer` after a type, which names a command, a list (`@[a b]`) or a
constant (`@$names`). All of it means the same as before, a default value too: `--jobs = 4`
takes a value and `target = main` may be left out, as in a `def`. A flag's parentheses may hold its other
spellings too, which mean the same flag: `--hotkey-file(--hf)`, `--screen-mode(-sm)` (Go's
single-dash names), `--fixed-strings(-F -s --string-mode)`. The first one-letter `-s` is its short
form, which joins clusters (`-vs`); an alias is offered where only it fits what is typed. Where
one of a command's flags has a name after one dash (`-csv`), each word with one dash is one
flag: `-stats` is then no `-s` with `tats` after it.

A value's type says what is offered when it names no source: `path` and `glob` offer files,
`directory` directories, and `bool` `true` and `false`. `string`, `int` and the other value types
offer nothing: their values are the user's to make up, unless the extern has a completer of its
own (`@complete`), which is then asked, beside the subcommands where those go too: `cargo `
offers the subcommands declared and the ones its completer finds. A parameter with no type offers
files, as it does in nushell today.

A call to an `extern` runs the program with its words exactly as written, as `^git` would. A flag
the extern does not declare is read as a switch, so a partial declaration still completes the
positionals after it. `extern --strict` turns undeclared flags, missing values and extra
positionals into parse errors.

## Flags, written the way the program spells them

Nushell's flags are `--long` and `-s`. Other programs have other conventions, and the completion
language lets an `extern` write each flag the way the program's man page does. None of these
spellings exist for a `def`: a `def` parameter binds a nushell variable, and these describe
someone else's command line. Writing one in a `def` is the parse error `ExternOnlySyntax`.

### Single-dash long flags, `+x` and `/X`

`find` spells its options with one dash, `xterm` turns some off with `+`, and Windows tools use
`/`:

```nu
extern find [...start: path, -name: string, -type: string@[f d l], -maxdepth: int]
extern xterm [-ls, +ls, -sb, +sb, -e: string]
extern robocopy [source: directory, destination: directory, /MIR, /R: int]
```

| Typed | Offered |
|---|---|
| `find . -` | `-maxdepth`, `-name`, `-type` |
| `find . -type ` | `d`, `f`, `l` |
| `xterm +` | `+ls`, `+sb` |
| `robocopy src dst /M` | `/MIR` |

`-name` is one flag named `name`, not `-n -a -m -e`. In a `def`, `-name` is an error.

### A flag given more than once: `-I*`

Without a marker, a flag is offered once. A `*` after the spelling says the program accepts it
again, as `cc -I include -I src` does:

```nu
extern cc [-I*: directory, -o: path, -c, ...files: path]
```

| Typed | Offered |
|---|---|
| `cc -I include -` | `-I`, `-c`, `-o`: `-I` again |
| `cc -o out -` | `-I`, `-c`: no second `-o` |

A flag inside a repeated group, `( … )*` or `( … )+` (see [Groups](#groups-one-of-at-most-one-at-least-one)),
can also come again. With `extern --strict`, a flag given once that comes again is an error
(`` `-o` is given already ``), under any of its spellings.

### A flag and its negation: `--[no-]track`

`git branch` reads both `--track` and `--no-track`, and the later one wins:

```nu
extern "git branch" [--[no-]track, --force(-f), name?: string]
```

| Typed | Offered |
|---|---|
| `git branch --` | `--force`, `--no-track`, `--track` |
| `git branch --track --` | `--force`, `--no-track`: it may still override `--track` |

`help "git branch"` lists both flags. The pair is one flag: a rule that names `--track` covers
`--no-track` too. The brackets hold what negates it, as the program spells that: Bazel's
`--[no]home_rc` is `--home_rc` and `--nohome_rc`.

### A value attached with `=`: `--seed=: T` and `--color[=]: T`

Some programs take a flag's value only in the same word, after an `=`: zig writes `--seed=N`,
and `zig build --seed 5` is no seed. The spelling ends in the `=`, as the man page writes it:
`--seed=: int`. `zig build --seed=` offers the values, and `--strict` rejects `--seed` alone or
with its value in the next word. Quoted, a spelling may end in `:` the same way, as Nim's
`"--mm:": string@[orc arc]` reads `--mm:orc`. Other spellings share it:
`--on-error(--on_error)=: string@[print halt]` reads `--on_error=halt` too.

GNU `grep` writes `--color[=WHEN]` in its man page: `--color` alone is allowed, and a value is
taken only when it is attached with `=`. A value in the next word is not the flag's: it is the
next argument. getopt calls this an optional argument. The completion language writes it with
`[=]` after the name:

```nu
extern grep [--color[=]: string@[always never auto], pattern: string, ...files: path]
```

| Line | How it reads |
|---|---|
| `grep --color foo a.txt` | `--color` with no value, then the pattern `foo` |
| `grep --color=always foo a.txt` | `--color` with the value `always` |
| `grep --color always a.txt` | `--color` with no value; `always` is the pattern |

At the prompt, `grep --color=` offers `always`, `auto`, `never`, and `grep --c` offers `--color`
and its attached forms (`--color=always`, …). The highlighter paints `always` as the flag's value
in the second line and as an ordinary argument in the third.

### A value that may be left out: `--bin?: T`

`cargo build --bin` builds every binary and `cargo build --bin demo` only `demo`; `git branch
--merged` lists the branches merged into `HEAD` and `git branch --merged main` those merged into
`main`. The value may be left out, and when it is given it is attached or the next word, unless
that word is an option. clap calls this `num_args(0..=1)` and argparse `nargs='?'`. A `?` after
the spelling says so:

```nu
extern "cargo build" [--bin?: string@cargo-bins, --release, --jobs(-j): int]
```

| Line | How it reads |
|---|---|
| `cargo build --bin` | `--bin` with no value |
| `cargo build --bin demo --release` | `--bin` with the value `demo` |
| `cargo build --bin --release` | `--bin` with no value: `--release` is an option |
| `cargo build --bin=demo` | `--bin` with the value `demo` |

`cargo build --bin ` offers the binaries, and `cargo build --bin -` the options. A flag spelled
`-?` is a flag named `?`.

### A value glued to the flag: `-I<dir>: T`

Some options take their value in the same word, as `cc -Isrc -O2` does. A `<name>` in the
spelling marks where the value goes, and the type after `:` is the value's:

```nu
extern cc [-I<dir>: directory, -O<level>: string@[0 1 2 3 s fast], -o: path, ...files: path]
```

| Typed | Offered |
|---|---|
| `cc -` | `-I`, `-O`, `-o` |
| `cc -Iinc` | `include/`, replacing only `inc` |
| `cc -O` | `0`, `1`, `2`, `3`, `fast`, `s` |

A value attached after `=` is written after the spelling, `-std=: string`, as above, never as a
hole after the `=`. Where a
declaration names the flag, in an attribute (`@at-most-one [--color --plain]`, `@global
[--color]`) or a section (`extern "ls --color always"`, `extern "gcc -std=c17"` for
`-std=: string`), it may leave the `=` out.

A count with no letter, as `git log -10` and `head -5` take, is a glued value of its own:
`"-<count>": int`. A spelling whose part right after the dashes has a type, as
`"--<opt: string@recipe-options.value>": string` does, names flags the provider lists: `mask
deploy --` offers them beside the extern's other flags.

### A named part inside the flag: `"-c:<stream: T>": U`

`ffmpeg` spells some options with a part of their own, `-c:v libx264` (the codec of the video
stream) or `-c:a aac` (of the audio). Here the `<stream>` has a type of its own inside the
brackets, so it is part of the flag's name, and the value is the next word as usual. The spelling
is quoted because a bare `:` would end it:

```nu
extern ffmpeg [
  -i*: path
  "-c:<stream: string@[v a s]>": string@[copy libx264 libx265 aac libopus]
  -y
  output?: path
]
```

| Typed | Offered |
|---|---|
| `ffmpeg -i in.mp4 -c:` | `a`, `s`, `v` |
| `ffmpeg -i in.mp4 -c:v ` | `aac`, `copy`, `libopus`, `libx264`, `libx265` |

The difference from `-I<dir>` is only whether the hole has its own type: `<dir>` without one *is*
the value; `<stream: T>` with one is part of the name.

Among parameters, any quoted word that begins with dashes and a name is a flag, a switch when
nothing follows it: `"--graph:factored"`. A positional whose value looks like an option lists it
as its value, `listen: string@["--listen=-"]`, and the word is then read as that positional where
it goes. Inside a word's `[ … ]`, quoted text is the text itself, dashes and all.

### A flag that takes several words: `--arg: (a: T, b: U)` and `--ids: ...T`

`jq --arg name value` gives `--arg` two words. The words a flag takes are written as the
parameters they are, in parentheses after it:

```nu
extern jq [
  --arg*: (name: string, value: string)
  --slurpfile*: (name: string, file: path)
  --raw-output(-r)
  filter: string
  ...files: path
]
```

| Typed | Offered |
|---|---|
| `jq --slurpfile data ` | files: the second word of `--slurpfile` is a path |
| `jq --slurpfile data a.json ` | nothing: the next word is the filter |
| `jq --slurpfile data a.json . ` | files |

They are parameters as an extern's are: a word that may be left out is `name?: T`, so
`cargo asm --callers-of 'foo.*' 3` and `cargo asm --callers-of 'foo.*'` both read
`--callers-of: (pattern: string, depth?: int)`, whose depth is taken unless the next word is an
option, and the last may be a rest, as `pwsh -File script.ps1 a b` reads
`-File: (script: path, ...args: string)`. A rest stops at the next option, unless a `--` before
it says the options end there, as they do on the line after a `--`: haxe's
`--run: (main: string, --, ...args: string)` and R's `--args?: (--, ...args: string)` take every
word after them, so `R --args --verbose` gives `--verbose` to the script, and nothing of R's is
offered after `--args`. Words may follow the `--` before the rest, as tcsh's script does:
`-b: (--, script: path, ...args: string)`. A `[ … ]` after a flag is the shape of its one word (see
[sequences](#the-shape-of-one-word-sequences)).

The AWS CLI takes a list after one flag, up to the next flag:
`aws ec2 terminate-instances --instance-ids i-0abc i-0def --dry-run`. A `...` before the type says
so:

```nu
def instances [] { [i-0abc i-0def i-0123] }
extern "aws ec2 terminate-instances" [
  --instance-ids: ...string@instances
  --dry-run
  --region: string@[us-east-1 eu-west-1]
]
```

| Typed | Offered |
|---|---|
| `aws ec2 terminate-instances --instance-ids i-0abc ` | the instance ids again |
| `aws ec2 terminate-instances --instance-ids i-0abc --` | `--dry-run`, `--region` |

With a `?`, the list may be empty, as clap's `num_args(0..)` is: `cargo tarpaulin --out --bin x`
and `cargo tarpaulin --out Html Lcov` both read `--out?: ...string@[Html Lcov Xml]`.

## The shape of one word: sequences

Many arguments have structure inside one word: `user@host:port`, `s/from/to/g`, `key=value`. A
*sequence* describes it: a `[ … ]` of named holes (`name: T`), literal text in quotes, and
optional parts in `( … )?`.

```nu
type ssh-target = [(user: string@users "@")? host: string@hosts (":" port: int)?]

extern ssh [destination: ssh-target, -p: int, -v*, ...command: string]
```

| Typed | Offered |
|---|---|
| `ssh ` | user names and hosts: either can start the word |
| `ssh bob@` | hosts, inserted after the `@` |

The highlighter paints `@` and `:` in `ssh bob@web1:22 uptime` as delimiters, and the status line
names the part under the cursor (`host: string`).

`type` gives a sequence a name so several externs can share it. A sequence can also be written in
place: `extern ssh [destination: [(user: string "@")? host: string@hosts], …]`.

Brackets hold the parts of one word, and parentheses words of their own: an extern's body is a
signature, as a `def`'s is, and its groups, a flag's words and a `type` that lists parameters
(see [Sharing flags](#sharing-flags-between-commands-type)) are written `( … )`. A part is never
a flag inside brackets, and a flag is always one among parameters.

Elements of a sequence are separated by spaces, commas or newlines. Inside a word, a bare type
name is a hole without a name (`[text "." ext: string]`), where among parameters it would be an
untyped positional. Its holes can't be optional (`name?:`) or rest (`...name:`): the parts that
may be left out or repeated are groups, `( … )?` and `( … )*`. Between the parts of a sequence, as
between parameters, a `|` separates alternatives: `--indent: ["tabs" | "spaces=" n: int]`.
Between types it makes a type that is either, wherever a type is written, a `def`'s parameter
too, where it is nushell's `oneof<int, string>`: `--format: string@$FORMATS | string` offers the
constant's values and takes any other word, under `--strict` too, where the constant alone would
be a closed set, and `--jobs: int | string@[auto max]` takes a number, `auto` or `max`. A `|` followed by a
type goes on with the type before it; one followed by a parameter (`name:`) or a flag begins an
alternative, so `(--quiet | --level: string@$LEVELS | string)?` is two alternatives.

A word is read wherever its parts fit. A hole ends where a literal after it starts, or where what it
reads does: an `int` reads digits after an optional `-`, a `float` or `number` a `.` and digits too,
and a hole whose values are all it can be (a list, a constant) reads one of them, so
`[n: float unit: string@[K M G]]` reads `1.5G`. A literal word such as `FS` is read only as a whole
run of letters, or of digits: `["FS" code: int]` reads `FS0026`, and `"host"` doesn't begin
`hostname`. After a value whose end is known, a word begins where it is written:
`["+M" a: string@[E S] "as"]` reads `+MEas`. A literal that mixes letters and digits (`0x`), or is one character (`P`, `_`), is read
wherever it is written: `["0x" hex: text]` reads `0xff`, and
`[verb: string@[copy paste] "_" name: string]` reads `copy_notes`. Where a literal of one
alternative claims the start of a word that it then doesn't read, the others read it:
`["//" package: string ":" name: string] | string` takes `//x`. A literal after which no name can
follow, as jj's postfix `-` (`main-`, the parents of `main`), may also be inside the hole before it
where it joins two parts of a name: with `[rev: string ("-")* ("::")?]`, `sub-main::` is the
revision `sub-main`, and `main-` is `main` and a `-`. A `:` followed by a port never joins: in
`[host: string (":" port: int)?]`, `web:http` is no host.

### A part of a word nushell has no type for: `text`

Inside a sequence, `text` reads one or more characters, up to the literal that follows it. Before
a final part, it runs to the *last* such literal: in `[text "." ext: string]`, `my.song.mp3` reads
`ext` as `mp3`. Text stops at a literal only where what comes after the literal starts too, and
reads on past it elsewhere: `[text (" " string@$KEYWORDS.value(value: limit) " " n: int)?]` reads
`size > 1` as text, stops before ` limit` in `size > 1 limit 5`, and doesn't read `size limit x`. A
hole of any other type ends at the first literal: `[host: string (":" port: int)?]` doesn't read
`web:http`. Whitespace or quotes inside a word are literals like any other, `(" ")*` or
`"'" text "'"`.

Two parts in a row whose boundary nothing marks are an error (`AdjacentParts`): two `text`
holes, or a `string` a command offers before another, as in `[file: path format: string]`, where
no character says where the path ends. The parts a `type` spread there begins or ends with
count, and so do those around a group a word may leave out: `[text (":" int)? text]` is one as
well. A literal between them marks it; when they are words of their own, they are parameters,
`(file: path, format: string)`.

### Lists inside a word

`list<T>` reads comma-separated values, and an item's values leave out those given before it:
`--state: list<string@[NEW ESTABLISHED]>` reads `NEW,ESTABLISHED`. Words of `key=value`, as `dd`
takes them, are a sequence of choices, each key with its own type:

```nu
extern dd [...ops: ["if=" if: path | "of=" of: path | "bs=" bs: string@[4k 1M]]]
```

`dd if=a.txt bs=` offers `1M`, `4k`.

## The shape of the call

### Groups: one of, at most one, at least one

`tar` needs exactly one of `-c`, `-x` and `-t`. Parentheses with `|` between the choices say so,
and a mark after the group says how many may be given:

```nu
extern tar [
  (--create(-c) | --extract(-x) | --list(-t))
  --file(-f): path
  --verbose(-v)
  ...members: path
]
```

| Typed | Offered |
|---|---|
| `tar -` | `--create`, `--extract`, `--file`, `--list`, `--verbose` |
| `tar -x -` | `--file`, `--verbose`; `--create` and `--list` are shown dimmed, "conflicts with --extract" |

With `extern --strict tar […]`, `tar -c -x -f a.tar` is a parse error (`--extract` cannot be used
with `--create`), and so is `tar -f a.tar` ("needs one of --create | --extract | --list
(exactly-one)").

| Group | Means | Example |
|---|---|---|
| `( a \| b )` | exactly one | `tar (-c \| -x \| -t)` |
| `( a \| b )?` | at most one | `git log (--oneline \| --format: string)?` |
| `( a \| b )+` | at least one, and they may repeat; a rest in it, `(...inputs: path)+`, needs one word | `git clean (--force(-f) \| --dry-run(-n) \| --interactive(-i))+` |
| `( a \| b )*` | any number, the last one wins | `rm (--force(-f) \| --interactive(-i))*` |
| `( a )` | `a` is required | `chown (--reference: path) ...files: path`, one reading of `chown` |

A choice can hold several flags, `((--a --b) | --c)?`: `--a` and `--b` go together and neither
goes with `--c`. `--[no-]x` is a choice of either spelling: `(--[no-]color | --plain)` takes
`--no-color` or `--plain`, not both.

A group asks only for what every line that takes it has to write:

| Body | What it asks |
|---|---|
| `(--exclude: string \| file: string)+` | nothing of `--exclude`: a line can take the group by giving a file |
| `((--a \| --b) --x \| --c)` | at most one of `--a` and `--b`, since a line can take `--c` instead |
| `((--a \| --b) --x)?` | at most one of `--a` and `--b`, since a line can leave the group out |
| `((--a \| --b))+` | at least one of them, and both may be given, since the outer group repeats |

A group that mixes flags and positionals, as `(--from-file(-f): path | filter: string)` does
for `jq`, is read as two forms of the command (see [Readings](#more-than-one-form-readings)).

### Sharing flags between commands: `...type`

`git diff`, `git show` and `git log` share dozens of output flags. A `type` that lists them, in
parentheses as the parameters they are, is spread into each extern with `...`:

```nu
# Diff output options
type git-diff-flags = (--stat, --name-only, --color[=]: string@[always never auto])

extern "git diff" [...git-diff-flags, --cached, ...paths: path]
extern "git show" [...git-diff-flags, object?: string]
```

`git show --` offers `--color`, `--name-only` and `--stat`. In the completion panel the spread
flags sit under a heading: the first line of the `type`'s comment ("Diff output options"), or its
name in words ("git diff flags"). A flag the extern declares itself wins over a spread flag of the
same spelling. Types may spread other types, and two that share a third (`...a ...b`, both
spreading `...base`) spread it once.

A spread `type` may hold positionals too, optional and rest ones and a `--`, as an extern body
does: `type rsync-args = (...sources: path, destination: string)` is then spread by each extern
that reads them, and is no word's type (writing it after `name:` is an error). One without those
is also the type of a hole that reads several words, as `find`'s expression does:

```nu
type find-expr = (term: find-term (("-o" | "-a")? term: find-term)*)
type find-term = ("!" term: find-term | "(" expr: find-expr ")" | -name: glob | -type: string@[f d l]
                 | -exec: string@(command --until [";" "+"]) | -print)
extern find [...start: path, ...expr: find-expr]
```

`find . -name x -o -` offers `-exec`, `-name`, `-print` and `-type`. A list of parameters spreads
only among parameters, and the shape of a word only into a word: `...` of the other kind is an
error, as is a part of a word whose type lists parameters, itself or as one of its choices.

In a `def`, `...name` is a rest parameter, as it always was; there is no spread.

### `--` in the body

Most programs read every word after `--` as an operand. A `--` in the body splits the positionals
into those before it and those after:

```nu
def git-branches [] { [main dev] }
extern "git checkout" [--force(-f), branch?: string@git-branches, --, ...paths: path]
```

| Typed | Offered |
|---|---|
| `git checkout ` | `dev`, `main` |
| `git checkout -- ` | files: after `--` only the paths are left |
| `git checkout -- -` | nothing: no flags after `--` |

In a `def`, `--` is an error. Inside a sequence, write the literal word as `"--"`.

### Subcommands and sections

An extern whose name has several words declares a subcommand, as before: `extern "git checkout"`.
The words are matched as the line is typed, and in the panel and the highlighter a subcommand
word is painted as one.

A subcommand's other names go in parentheses after its word, as a flag's other spellings do:

```nu
extern tmux [-L: string]
extern "tmux new-window(neww)" [-d, -t: string@[main work]]
```

`tmux neww -` offers `-d` and `-t`, and the subcommand is listed as `new-window (neww)`. A
command's own other names are nushell aliases, `export alias moor = moar`; an alias that names a
subcommand by another last word (`export alias "git co" = git checkout`) is one of its names too.

An extern whose name holds a flag (and optionally its value) is a *section*: its body applies
only while that flag is on the line. `iptables -m state` loads the `state` match, whose options
then follow:

```nu
extern iptables [
  --append(-A): string@[INPUT OUTPUT FORWARD]
  --match(-m)*: string@[state tcp comment]
  --jump(-j): string@[ACCEPT DROP]
]
extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED RELATED]>]
extern "iptables -m tcp" [--dport: int, --sport: int]
```

| Typed | Offered |
|---|---|
| `iptables -m ` | `comment`, `state`, `tcp` |
| `iptables -A INPUT -m state --` | `--jump`, `--match`, `--state` |
| `iptables -A INPUT -m tcp --` | `--dport`, `--jump`, `--match`, `--sport` |
| `iptables -m state -m tcp --` | the options of both sections |

A section opens wherever its flag is: alone, with `=value`, or inside a cluster of short flags
(`pacman -Sy` opens `extern "pacman -S"`). A section may open inside another, by a flag the outer
one declares: `extern "pacman -Q -o"` applies once `pacman -Q` has opened `-o`. A subcommand's
section opens for an `@global` flag written before the subcommand too: `cargo semver-checks -Z
unstable-options check-release` opens `extern "cargo semver-checks check-release -Z
unstable-options"`. The parent has to declare the flag; a section of an undeclared flag is an error
(`RouteFlagNotDeclared`).

Each value of a flag that may come again (`-m*`) keeps its section open, as iptables loads every
match it is given. A later value of a flag given once replaces the earlier one, and so does its
section, as does one a `( … )*` group repeats, where the last one wins: with
`extern ffmpeg [(-f: string@[mp4 hls])*, …]`, `ffmpeg -f mp4 -f hls -` offers the options of
`extern "ffmpeg -f hls"` and not those of `-f mp4`, and `-f` again for the next output.

### More than one form: readings

GNU `ln` has several synopses: `ln TARGET LINK` and `ln -t DIR TARGET…`. Declaring an extern
again in the same scope adds a *reading* instead of replacing it:

```nu
extern ln [--symbolic(-s), target: path, link_name?: path]
extern ln [--symbolic(-s), --target-directory(-t): directory, ...targets: path]
```

Completion follows every reading the line still fits and merges what they offer. `ln -t ` offers
directories (only the second reading has `-t`). With `--strict`, a call is fine when it fits one
of the readings. An `extern` in a nested block shadows the outer ones rather than adding to them.

## Where values come from: sources

The `@` after a type says where a value's candidates come from. What a `def` already has works
the same in an `extern`:

| Source | Example | Offers |
|---|---|---|
| A list | `string@[always never auto]` | the words |
| A command | `string@git-branches` | what the command returns, as any completer |
| A constant | `string@$colors` | the items of the list `const colors = […]` |

The completion language adds tables, built-in lists and delegation. A source goes on the type
whose values it lists: `int | string@[auto max]` takes a number, `auto` or `max`, and
`int | string@[auto max] | string` any word besides. A source after a whole `oneof<…>` is an
error, since it would say neither.

### Tables: `@provider.column`

A command whose output is a table can serve several holes at once, each with a column. Written
with a `.column`, or declared to answer with a table or with `@refresh`, it is a *provider*: it is
run once, its rows are kept (see [Caching](#caching)), and each hole takes the values of its
column, the one named like the hole or `value` where none is written:

```nu
def git-refs []: nothing -> table<name: string, kind: string, description: string> {
  [[name kind description]; [main branch "default branch"] [dev branch "work in progress"] [v1.0 tag "first release"]]
}

extern "git switch" [branch?: string@git-refs.name(kind: branch)]
```

`git switch ` offers `dev` and `main`, described as "work in progress" and "default branch". The
`(kind: branch)` keeps only the rows whose `kind` is `branch`. A `description` column becomes the
menu description; other columns are shown beside the value.

A constant table works the same: `string@$kinds.name` for `const kinds = [[name description]; …]`.
A constant record is the short way to write values and what each means:

```nu
const colors = {always: "Color the output", never: "Plain output", auto: "Color on a terminal"}
extern grep [--color[=]: string@$colors]
```

The record stands for the table of its keys, in a `value` column, and their descriptions.

A constant or a provider may answer as a completer does, its values under `completions` and how
they are offered under `options`. `case_sensitive: false` lets `--strict` take any case of a
value, as rclone takes `--log-level info` for `INFO`:

```nu
const LEVELS = {options: {case_sensitive: false}, completions: {INFO: "Information", DEBUG: "Everything"}}
extern --strict rclone [--log-level: string@$LEVELS]
```

Inside a word, the values are read in any case as well: with
`--size: [n: int unit: string@$UNITS]`, `4kib` reads, and `4k` offers `KiB`.

The rows are ranked as the menu ranks any values, those used before first; among the rest, version
numbers are in the order of their versions. A provider whose order means something (most likely
first, as `gh config set prompt` lists `enabled` before `disabled`) answers as a completer does,
with the rows under `completions` and `options: {sort: false}`; a `.column` of that answer keeps
its order too.

### Joins: a value elsewhere on the line narrows the rows

When a provider has a column named like another hole or flag of the call, the value written there
narrows its rows, left or right of the cursor:

```nu
def k8s-objects []: nothing -> table<kind: string, name: string, namespace: string> {
  [[kind name namespace];
   [pod web-1 default] [pod web-2 default] [service web default] [pod coredns kube-system]]
}

extern "kubectl logs" [
  --namespace(-n): string@k8s-objects.namespace
  name: string@k8s-objects.name(kind: pod)
]
```

| Typed | Offered |
|---|---|
| `kubectl logs ` | `coredns`, `web-1`, `web-2` |
| `kubectl logs -n kube-system ` | `coredns` |
| `kubectl logs web-1 -n ` | `default`: the pod already says which namespace |

The flag `--namespace` and the hole `name` join the columns `namespace` and `name` by name (`-` and
`_` count as the same). What a source offers and its `description` join nothing: a constant record's
values don't narrow by a sibling named `value`. The holes of a word join wherever its `type` names
them: `[session ":" window: string@windows.window]`, where `type session = [session: …]`, narrows
the windows to the session written, as the same word written in one `type` does. Each place a `type`
is written joins on its own: in `["mongodb://" host: string "/?" kv ("&" kv)*]`, the value after
`journal=` is narrowed by `journal`, not by the `tls` written before it. A hole named otherwise
(`pod: string@k8s-objects.name`) narrows nothing. A column whose type differs from the hole's is an
error (`JoinTypeMismatch`).

### Provider parameters

A provider can take parameters, bound by name from the call:

```nu
def pods [--namespace: string]: nothing -> table<name: string> {
  ^kubectl get pods --namespace ($namespace | default default) -o name
  | lines | str replace 'pod/' '' | wrap name
}

extern kubectl [--namespace(-n): string]
extern "kubectl logs" [pod: string@pods.name]
```

In `kubectl -n kube-system logs `, `pods` is run with `--namespace kube-system`: parameters bind
from the holes and flags of the call and of its parent commands, by long name or short letter. A
required parameter that nothing can bind is an error (`UnboundProviderParameter`). A provider may
also declare `token`, `place` or `buffer`, which it then receives as any completer does (see
`completions.external.completer` in `doc_config.nu`).

### Built-in lists

| Source | Offers |
|---|---|
| `@hosts` | the `Host` names of `~/.ssh/config` |
| `@users`, `@groups` | user and group names |
| `@signals` | `TERM`, `KILL`, `HUP`, … with what each does |
| `@processes` | process ids, described by their names |
| `@env` | environment variable names |
| `@cwd` | on a `directory` hole: the directory later paths and providers are relative to, as in `git -C repo add `; the last one the call names, glued too (`-C<dir>`), and also that of a command line it hands on (`env -C repo make `) |

```nu
extern kill [-s: string@signals, ...pids: int@processes]
extern git [-C: directory@cwd]
extern "git add" [...paths: path]
```

`kill -s TE` offers `TERM`; `git -C src add ` offers the files in `src`.

### Delegation: an argument that is a command line

`sudo`, `find -exec`, `xargs` and `ssh host cmd` take another command as their arguments. A
delegating source completes those words as the command line they are:

```nu
extern sudo [-u: string@users, ...command: string@command]
extern find [...start: path, -name: string, -print, -exec: string@(command --until [";" "+"])]
```

| Typed | Offered |
|---|---|
| `sudo -u root git checkout ` | what `git checkout` offers |
| `find . -exec rm -` | `rm`'s flags |
| `find . -exec rm '{}' ';' -` | `find`'s flags again: `;` ended the command |

| Source | Reads |
|---|---|
| `@command` | the rest of the words as a command line; on a flag, the name of a command, `bat --pager less` or attached, `flatpak run --command=bash`, and with `...`, the rest of the call as a command line, `nix shell --command: ...string@command` reads `nix shell --command hello -g x` |
| `@(command --until [";" "+"])` | a command line up to one of the words. `--repeat`: several command lines, one after the other, as `tmux a ; b` takes. `--placeholder WORD`: a word that stands for an argument (`{}`, `@@`). |
| `@(argv-of CMD)` | the words as the arguments of the extern `CMD`, which may be another module's: it is looked for when completing, and its module is loaded with the one that names it (`delta` hands words to `git log`); `--split ","` splits one word into them, as `gcc "-Wl,<args>": string@(argv-of ld --split ",")` reads `-Wl,--gc-sections` |
| `@(script sh)` | the word, or the words of a rest, as one POSIX shell command, quotes included: `bash -c 'git checkout ` completes `git checkout` |
| `@(script nu)` | the same as Nushell code, with its pipelines and commands: `nu -c 'ls \| sort-by ` completes the columns of `ls` |
| `@remote`, `@(remote dest)` | a command line run on the host that the hole `dest` names (see below) |

`@(remote dest)` is how `std/completions`' `ssh` completes `ssh host git ch`. When the extern has a
command-wide completer (`@complete`), that completer answers; the standard `ssh` asks the remote
host. Without one, the line completes from what is declared for that host, and never offers local
files.

## Attributes

Attributes are written on the lines above a declaration, like `@example`. The completion language
adds the nine in this table, and these nine are all of them. Nushell's own attributes (`@example`,
`@search-terms`, `@category`, `@complete`, `@complete external`, `@deprecated`, `@interactive` and
`@structured`) are unchanged. `help attr` lists every attribute.

| Attribute | Goes on | What it says |
|---|---|---|
| `@global` / `@global [flags]` | `extern` | the flags (all, or those listed) may also follow its subcommands |
| `@prefix` | `extern` | a unique prefix stands for a long flag or a subcommand |
| `@expand provider` | `extern` | the first word may be a user alias that a provider expands |
| `@bundle` | `extern` | the first word may pack option letters without a dash |
| `@no-terminator` | `extern` | `--` does not end the options |
| `@options-first` | `extern` | the first positional ends the options |
| `@at-most-one [flags]` | `extern` | at most one of the flags may be given |
| `@requires [when] [needs]` | `extern` | giving one of `when` requires one of `needs`, flags or positionals |
| `@refresh policy` | `def` (a provider) | when the provider's kept rows go stale |

An attribute that says how words are read belongs to the `extern` it is written on, one reading
of the command, as `@options-first` on a second reading of `dmd` leaves the first alone;
`@expand` names the command, whichever reading carries it. The eight `extern` attributes on a
`def` are an error ("only applies to an `extern`"), and so is
`@refresh` on an `extern` ("only applies to a `def`"). An attribute that names a flag must name
one the extern declares, or one that reaches it from an `@global` extern it is a subcommand of:
`@at-most-one [--sso-session --profile]` on `extern "aws sso login"`, where `aws` declares
`--profile` with `@global`.

### `@global`

kubectl's `--namespace` can come after any subcommand: `kubectl get pods -n kube-system`.

```nu
@global [-n]
extern kubectl [--namespace(-n): string@[default kube-system], --context: string]
extern "kubectl get" [resource?: string@[pods services]]
```

Without `@global`, `kubectl get -` offers nothing, and in `kubectl get -n ` the `-n` is an unknown
switch, so the resource list is offered. With it, `kubectl get -` offers `--namespace` and
`kubectl get -n ` offers `default`, `kube-system`. Bare `@global` makes every flag global, of the
declaration it is written on: another reading's `--version` stays its own. A subcommand's own flag
of the same spelling shadows the inherited one.

### `@prefix`

tmux, git and getopt_long programs accept any unique prefix: `tmux new-w` is `new-window`.

```nu
@prefix
extern tmux [-L: string]
extern "tmux new-window" [-d, --name(-n): string, -t: string@[main work]]
extern "tmux new-session" [-s: string, -d]
```

Without `@prefix`, `tmux new-w` is an unknown subcommand and `tmux new-w -` offers only `-L`.
With it, `new-w` binds `new-window` (and is painted as a subcommand), so `tmux new-w -` offers
`--name`, `-d`, `-t`. `tmux new` stays unknown: it starts two subcommands. On `extern "git log"`,
`@prefix` lets `--form` stand for `--format`.

### `@expand`

git aliases are the user's own: `git co` may mean `git checkout`. A provider lists them as a table
of `name` and `expansion`:

```nu
def git-aliases [] { [[name expansion]; [co checkout] [sw "switch --create"]] }

@expand git-aliases
extern git [--version]
extern "git checkout" [--force(-f), branch?: string@[main dev]]
extern "git switch" [--create(-c): string, --detach, branch?: string@[main dev]]
```

Without `@expand`, `git co ` offers only `--version`. With it, `git co ` offers the branches and
`git co -` offers `--force`, as `git checkout` does; `git sw x -` offers `--detach`, since `x` is
the value of the expanded `--create`. A real provider would read `git config --get-regexp alias`.

### `@bundle`

tar's first word may be its option letters without a dash, with each letter that takes a value
taking the next word:

```nu
@bundle
extern tar [-x, -c, -t, -v, -z, -b: int@[10 20], -f: path, ...members: path]
```

Without `@bundle`, `tar xbf ` offers files (`xbf` is an argument). With it, `tar xbf ` offers `10`,
`20` (the value of `b`), and `tar xbf 20 ` offers files (the value of `f`).

### `@no-terminator`

For a program whose parser gives `--` no meaning:

```nu
@no-terminator
extern tool [--verbose, ...args: string]
```

Without the attribute, `tool -- --` offers nothing; with it, `--verbose`.

### `@options-first`

`python script.py --port 80` gives `--port` to the script: python reads its own options only up to
the script, and every word after it is the script's. getopt reads options so when its option
string starts with `+`, and ssh, env, sudo, docker run and the script interpreters all do:

```nu
@options-first
extern python3 [-c: string, -m: string, -u, script?: path, ...args: string]
```

Without the attribute, `python3 script.py -` offers `-c`, `-m` and `-u`, and with `--strict`,
`python3 script.py --port 80` is an error (no flag `--port`). With it, the words after `script.py`
are its arguments: nothing of python's is offered, even where no positional is left to give
(`gron data.json -`), and the line is fine. A rest that is a command
line (`@command`) ends the options without the attribute, as `sudo` shows.

### `@at-most-one`

A `( a | b )?` group covers flags written side by side. `@at-most-one` is for sets that overlap:
curl's `--silent` excludes both `--verbose` and `--progress-bar`, which go together.

```nu
@at-most-one [--silent --verbose]
@at-most-one [--silent --progress-bar]
extern curl [--silent(-s), --verbose(-v), --progress-bar(-#), --output(-o): path, url?: string]
```

`curl -s -` offers `--output`, with `--verbose` and `--progress-bar` dimmed. `curl -v -` offers
`--output` and `--progress-bar`.

### `@requires`

```nu
@requires [--key] [--cert]
extern curl [--cert(-E): path, --key: path, --insecure(-k), url?: string]
```

`curl -` offers `--cert` and `--insecure`, with `--key` dimmed ("requires --cert"). Once `--cert`
is on the line, `--key` is offered. With `extern --strict`, `curl --key k.pem https://example.com`
is a parse error.

A need may name a positional instead: `@requires [--edit-page] [command]` on
`extern tldr [command?: string, --edit-page]` makes `tldr --edit-page` without a page a parse
error under `--strict`.

### `@refresh`

A provider's rows are kept between requests. `@refresh` says how long:

```nu
@refresh --watch [.git/HEAD .git/refs .git/packed-refs]
def git-refs []: nothing -> table<name: string> {
  ^git for-each-ref --format '%(refname:short)' | lines | wrap name
}
```

| Policy | Rows are fetched again |
|---|---|
| `@refresh once` | never in this session |
| `@refresh live` | at every request: nothing is kept |
| `@refresh 30sec` | when older than 30 seconds; the old rows show while new ones are fetched |
| `@refresh --watch [paths]` | when one of the files (relative to the working directory) changes |
| `@refresh 5min --watch [paths]` | at whichever comes first |

A provider's rows also go stale when a file its run read (`open`, `ls`, `glob`) changes, so
`--watch` names only the files an external command reads, as `^git` reads `.git/HEAD`; without
`@refresh`, that is all that makes them stale. `once` keeps rows for the session whatever changes.
Rows of a run that reads more than can be watched are kept for a while only, whatever the
time-to-live (see [Caching](#caching)).

## What works where

`extern` bodies take everything below. A `def` signature takes nushell's own parameter syntax and
nothing else. A `type` written `( … )` takes what an `extern` body does, and one written `[ … ]`
the parts of a word: literals, holes and groups.

| Construct | Example | `extern` | `def` | `type` |
|---|---|---|---|---|
| `--long(-s)`, `--long`, `-s` | `--force(-f)` | yes | yes | in `( … )` |
| other spellings | `--hotkey-file(--hf)`, `--screen-mode(-sm)`, `--fixed-strings(-F -s --string-mode)` | yes | an error | in `( … )` |
| positional, optional, rest | `name: T`, `name?: T`, `...name: T` | yes | yes | in `( … )`; in `[ … ]` only `name: T` or a bare `T` |
| list, command or constant source | `@[a b]`, `@git-branches`, `@$names` | yes | yes | yes, and a `def` parameter typed with the alias gets it |
| single-dash long flag | `-name: string` | yes | `ExternOnlySyntax` | in `( … )` |
| `+x`, `/X` | `+ls`, `/MIR` | yes | `ExternOnlySyntax` | in `( … )` |
| negatable flag | `--[no-]track` | yes | `ExternOnlySyntax` | in `( … )` |
| value attached, or only when attached | `--seed=: T`, `--color[=]: T` | yes | `ExternOnlySyntax` | in `( … )` |
| value that may be left out | `--bin?: T` | yes | `ExternOnlySyntax` | in `( … )` |
| repeatable flag | `-I*: directory` | yes | `ExternOnlySyntax` | in `( … )` |
| glued value | `-I<dir>: directory` | yes | `ExternOnlySyntax` | in `( … )` |
| quoted spelling with a typed part | `"-c:<s: T>": U` | yes | `ExternOnlySyntax` | in `( … )` |
| several words for a flag | `--arg: (a: T, b?: U)` | yes | `ExternOnlySyntax` | in `( … )` |
| values up to the next flag | `--ids: ...T` | yes | `ExternOnlySyntax` | yes |
| sequence, literal | `[user: string "@" host: string]` | yes | `ExternOnlySyntax`; a named sequence `type` is accepted as `string`, without its completion | yes |
| `text` | `[text "." ext: string]` | in sequences | unknown type | yes |
| group | `( a \| b )`, `?`, `*`, `+` | yes | `ExternOnlySyntax` | yes |
| spread | `...git-diff-flags` | yes | `...name` is a rest parameter, as always | yes |
| `--` | `[…, --, ...paths: path]` | yes | `ExternOnlySyntax` | at the top of a spread `type`; in a sequence write `"--"` |
| subcommand, section | `extern "git --bare init"`, `extern "iptables -m state"` | in the name | no | no |
| table source | `@git-refs.name(kind: branch)` | yes | `ExternOnlySyntax` (a `$const.column` is read as a plain constant list) | yes; a `def` parameter of that type completes nothing from it |
| built-in list | `@hosts`, `@signals`, … | yes | unknown command | as for table sources |
| delegation | `@command`, `@(command …)`, `@(argv-of …)`, `@(script …)`, `@(remote …)` | yes | not a constant (`argv-of` names an extern found when completing) | as for table sources |
| the eight `extern` attributes | `@prefix`, `@global`, … | yes | error | no |
| `@refresh` | `@refresh live` | error | yes, on a provider | no |
| nushell's own attributes | `@example`, `@complete`, … | as before | as before | no |

A `type` is lent to a `def` when the `def` names it: `type color = string@[red green blue]`, then
`def paint [c: color]`. Sources a `def` cannot use itself (tables, built-in lists, delegation) are
not lent.

## Reference

### Grammar

```text
extern NAME [ PARAM … ]             NAME := "cmd sub(other …)? (FLAG VALUE?)…"
type NAME = TYPE | ( PARAM … )      (elements separated by spaces, commas, or newlines)

PARAM    := name: TYPE | name?: TYPE | ...name: TYPE | name | "literal" | FLAG | --
          | ( PARAMS ) | ( PARAMS )? | ( PARAMS )* | ( PARAMS )+ | ...PARAMTYPE
PARAMS   := PARAM … ( | PARAM … )*
WORD     := [ PART … ]              (the parts of one word)
PART     := "literal" | name: TYPE | TYPE
          | ( PARTS ) | ( PARTS )? | ( PARTS )* | ( PARTS )+ | ...WORDTYPE
PARTS    := PART … ( | PART … )*
TYPE     := int | string | path | directory | glob | bool | any | …
          | text | TYPENAME | WORD
          | list<TYPE> | TYPE@SOURCE | TYPE | TYPE
FLAG     := SPELLING MARKERS (: VALUE)?
SPELLING := --long(-s …) | --long | -s | -long | +x | /X | --[NEGATION]long
          | -X<name> | -X<name: TYPE> | "QUOTED SPELLING"
MARKERS  := *? ([=] | = | ?)?          (`=` ends the spelling: the value is attached so)
VALUE    := TYPE | ...TYPE | ( PARAMETER … ( ( -- PARAMETER … )? ...name: TYPE )? )
PARAMETER := name: TYPE | name?: TYPE
SOURCE   := [words] | "cmd" | cmd | $const | cmd.col((k: v, …))? | $const.col((k: v, …))?
          | hosts | users | groups | signals | processes | env | cwd
          | command | remote
          | (command --until [..] --placeholder WORD --repeat)
          | (argv-of CMD --split S) | (script SH | nu) | (remote HOLE)
```

A `type` of parameters that holds `name?:`, `...name:` or `--` is spread into an extern and is no
hole's type. Sequence `type`s may refer to each other before they are declared, so they can be
mutually recursive (`tmux-format` and `tmux-expr`); other `type`s are declared before use.

### Reading the call

- **Words and characters.** The brackets say it: a `[ … ]` reads the characters of one word, and a
  rest of one reads each of its words so, `...env: [name: string@env "=" text]` reads `A=1 B=2`. A
  `( … )`, and a command line, reads whole words: `...expr: find-expr` reads `find`'s expression.
- **Both sides of the cursor.** The whole line is read, including what is right of the cursor, so
  a value written later narrows what is offered now (joins, readings, rules).
- **Undeclared flags.** Outside `--strict`, a flag the extern does not declare is read as a
  switch, so later positionals and files still complete.
- **Positionals after a rest.** A positional declared after a rest takes the last words, as `cp`'s
  destination does: `[(...inputs: path)+, output: string@archives]` reads `ouch a b out.zip`, and
  completes the last word typed as the output.
- **Words that fit nowhere.** Where a word before the cursor is no value its hole takes (`b` of
  `-perm: string@[a]`), and nothing else then reaches the cursor, the words are read again with it
  taken as its hole's, so what follows still completes. `--strict` rejects the word.
- **Readings.** Every `extern` of one name in the same block or module is a reading; a nested
  block's shadows them. A group that mixes flags and positionals splits into readings too (at most
  64). A reading the line contradicts (a flag it lacks, a sequence it can't match, a broken rule,
  a value a closed list or table doesn't hold) is dropped; the offers of the rest are merged. When none is
  left, all of them answer.
- **Sections.** `extern "cmd --flag"`, `extern "cmd --mode fast"` and `extern "cmd --mode=fast"`
  open when the flag (with that value) is on the line, including inside a cluster of short flags.
  A literal value in a section's name is offered as a value of its flag.
- **Ordering.** A value used before comes first, above all one used with this command. After those,
  `@users` and `@signals` keep their own order. Sets of version numbers sort by version:
  `0.10.0 < 0.100.0`, `1.0.0~rc1 < 1.0.0-alpha < 1.0.0 < 1.0.0+build`; sets of whole numbers by
  value, `2` before `10`. Only a source that answers with `sort: false` is listed as it answers.
- **Inside a word.** What is typed of a structured word is matched from its start, a provider's
  values as a list's: `-comm` completes the `committerdate` after the `-`, and is no loose match of
  it, and `backend:` is no `backend`. The menu's looser
  matching applies to whole values. Where nothing of a part is typed yet, the literals that may
  begin it are offered beside its values: `--o: string@[a b] | ["x=" text]` offers `a`, `b`, `x=`.

### `extern --strict`

`extern --strict` checks every call when it is parsed, against the same declaration completion
reads: unknown flags (`-x`, or `+x` where the command declares flags spelled so), missing values,
a value not in a fixed list (`--color=sometimes`), missing positionals, positionals beyond those a
reading declares, and broken group or attribute rules. The body is the whole signature, as a
`def`'s is: `extern --strict "shards install" [--frozen]` takes no positional, and
`ruff rule --all E501` is an error of `extern "ruff rule" [(--all | rule: string)]`. A command
that takes positionals it doesn't name says so with a rest, `...args: any`, and its options are
still checked. As on `main`, `--help`, a flag spelled
at run time and the items of a spread list pass unchecked, and a word that begins as a signed
number does (`-10`, `+5`, `-1e5`, a slice `-3:-1`) is a value, unless the command declares a flag
spelled so (`ssh -4`).

The call is routed as completion routes it. Options written before a subcommand are checked as the
options of the command they follow, so `jj -R repo log -r @` is the `jj log` it runs, and an
`@global` option written there counts toward the rules of the subcommand. A value is checked by
the grammar that completes it: one of a list or a constant table or record, a number where an
`int` goes, and a sequence (`8080:public`) that must read as its `type`, each hole of it as the
values that hole offers. Words a grammar of their own reads, `find`'s expression or `--arg name
value`, are read as it too: `find . -type q` is an error where `-type` takes `f`, `d` and the rest.
A word a glued flag reads, `-O9` of `-O<level>: string@[0 1 2 3 s fast]`, must read as its
spelling. The words a rest hands to another extern, `@(argv-of cargo)`, or a command line that
names it first (`sudo git push`), are checked as its call, when it is declared strict.

The externs in sight where the call is written are what it is checked against, wherever in their
block they and the types they spread are declared. The subcommand the call reaches decides whether
it is checked: it must be declared `--strict`, or a section the call opens must be. Where no
reading fits, the errors are those of the reading that knows the flags the call writes:
`fresh --cmd config` is missing the action of `extern "fresh --cmd config"`, rather than another
reading's unknown flag. Where a command takes subcommands and no positionals, a word that names
none is an unknown subcommand, and the words after it are its own. A word where a subcommand goes
that names none may be an `@expand` alias, which only a run of its provider can read, so such a
call isn't checked. Nor is what is too big to read, a word of more than 4 096 bytes that a
sequence (`[ … ]`) reads or a call that takes more work to read than [the limits](#constants) let
it: that is left to the program. So is a call that fits none of the first 64 forms its groups of
alternatives make, unless it has a flag that no form declares, which is an error. A value checked
against a list or a constant is checked at any length.

### Declaration errors

Each of these is a parse error of the declaration:

| Error | Example |
|---|---|
| `ExternOnlySyntax` | `def f [--color[=]: string] {}`: "Optionally attached values (`--name[=]: T`) are only available in `extern`." |
| `UnknownSourceColumn` | `extern g [b: string@refs.title]`: "`refs` has no column `title`", with the columns it has |
| `JoinTypeMismatch` | `extern k [port: string, p: string@pods.name]` where `pods` has `port: int` |
| `RouteFlagNotDeclared` | `extern "git --bear init" […]` when `git` declares no `--bear` |
| `UnboundProviderParameter` | `x: string@logs.line` where `def logs [pod: string]` and nothing binds `pod` |
| `AdjacentParts` | `type t = [a: text b: text]`, `[file: path format: string]` |
| `InvalidSequence` | malformed sequences: `[a?: string]`, a flag or a bare `--` inside a word, a spread of the other kind, a positional or `--` in an extern's name, … |

### Editor support

- **Highlighting.** A call to a declared extern is painted from its declaration: flags, values,
  sequence delimiters (`@`, `:`), subcommand words (with the `shape_external` style, so themes
  need no new keys), and matching brackets inside sequences. Highlighting never runs a provider or
  any user code; it reads only the declarations and constant tables. It has a fixed work budget
  per call, and a call over it keeps nushell's plain highlighting.
- **Status line.** It names the parameter at the cursor, also inside a sequence
  (`ssh bob@` → `host: string`), the command a delegation runs, and the other readings.
- **Examples.** Press Alt+Down after `ls | sort-by ` to see examples for `sort-by`. Choose
  `sort-by modified` and press Enter to put `ls | sort-by modified` on the command line.
  Changing the layout of `examples_menu` keeps the same examples. When a preview is too long
  to fit, Alt+Down and Alt+Up scroll it by half a page. Close the preview with Esc before
  opening the examples.
- **Declarations.** In `extern` and `type` bodies, completion offers providers, constant tables,
  their columns and fixed-column values, parent flags in section names, and type names.
- **LSP.** Hover shows a `type`'s full right-hand side and the joins of a hole; go-to-definition
  works for providers, constants, types and parent flags; semantic tokens come from the same
  highlighter; file completion is the prompt's.

## Caching

### What `main` does

`main` keeps whole answers by the text before the cursor: `ls fo` and its list. The next request
whose text extends a kept one (`ls foo`) narrows that list instead of asking again. It keeps
`$env.config.completions.cache_size` answers (100 by default) and forgets all of them when `PATH`,
the working directory (or its modification time), the set of commands or the config changes. A
custom completer's answer is kept unless it returns `options: {cache: false}`. Setting
`cache_size` to `0` turns it off.

Because the key is the typed text, the same question asked from another line is asked again, a
completer that depends on what is typed can be narrowed from an answer it gave for other text,
and narrowing a kept list can show what has since gone.

### What this replaces it with

Completion keeps the answers to the questions that are slow to answer, keyed by the question, not
by the text. Every request ranks what is kept against the text typed now, so typing more of a
word, or deleting from it, costs a match, not a new scan.

| What is kept | Until |
|---|---|
| the programs on `PATH` | a `PATH` directory is modified |
| the entries of a directory (up to 64 directories) | it is modified |
| what a custom completer returned, for the same line before the word (up to `cache.answers`, 100) | 30 seconds have passed, or the environment (as for a provider, below), the working directory or the set of commands changes |
| what a delegated line's `paths` and `commands` closures returned | about 30 seconds |
| the rows of each provider (`@provider.column`) and of the pipelines value completions read (up to `cache.sources`, 256, and `cache.cells`, 250 000) | its `@refresh` says, or as below |

A custom completer is kept only when it declares none of `token`, `place` and `buffer`: one that
is told what is typed can answer differently for each text. An `@interactive` completer is never
kept.

A provider's rows are kept by the provider, the values bound to its parameters, the working
directory and the environment (all variables but `PWD`, `OLDPWD`, `CMD_DURATION_MS` and
`LAST_EXIT_CODE`, and the config). Without `@refresh`:

- a provider that reads files with `open`, `ls` or `glob` is kept until one of them changes (up
  to 64 files are watched; a file missing at the time counts, so creating it ends the rows);
- one that runs an external program or a system command such as `ps` is kept for `cache.untraced`
  (2 seconds);
- a run that failed is tried again after `cache.untraced`, whatever `@refresh` says.

With a time-to-live or `--watch`, a change to a file the run read ends the rows too. A run that
read more than 64 files, or a directory of more than 2 048 entries, can't be watched, so its rows
are kept no longer than `cache.untraced` whatever the time-to-live says. Only `once` keeps them.

Kept rows are offered at once. Stale rows are offered at once too, while a run fetches them again
in the background. Rows that aren't there yet are waited for 100 ms; after that the menu opens
without them and fills in when the run ends. A newer keystroke stops a run nobody waits for any
more, together with the programs it started. In the completion panel a suggestion that came from
kept rows is marked with a dim `↻`.

### Controlling it

Every bound is in one record, `$env.config.completions.cache`:

| Field | Default | What |
|---|---|---|
| `answers` | 100 | custom completer answers kept; `0` keeps nothing, of any kind |
| `sources` | 256 | sources whose rows are kept |
| `cells` | 250 000 | cells of those rows, in all |
| `untraced` | `2sec` | how long rows read from what can't be traced stay fresh |
| `live` | `[]` | commands, by their first words (`kubectl`, `"docker ps"`), whose completions are never kept |

`cache_size` is still read, as `cache.answers`.

- `cache.answers = 0` keeps nothing, of either kind: every request asks every completer and runs
  every provider again, as `@refresh live`.
- `cache.live` turns it off for the commands it names: their providers run, and their completers
  are asked, for every request, as `@refresh live` and `cache: false` would.
- `@refresh live` turns it off for one provider.
- A completer returns `{completions: $items, options: {cache: false}}` to be asked again each time.

F5, the default `refresh_completions` binding, closes an open menu and opens the completion menu
again with everything kept for it found out again: kept rows are marked invalidated, so they are
offered while they are fetched again, and the kept completer answers are forgotten. Any menu
without a `source` can be opened that way, with `{send: menu, name: <menu>, refresh: true}`.

`debug complete` shows what is kept (its `kept` field) and whether each source was answered from
it (`cached: hit` or `miss`).

## Loading completions on demand

A config that `use`s every completion module it might need parses all of them at startup and
keeps them for the whole session. A directory of modules can be loaded on demand instead:

```nushell
$env.config.completions.modules = [~/nu_scripts/custom-completions]
```

At each prompt the directories that changed are read again, on a thread of their own, for the
commands their modules export: their `export extern`, `export def` and `export alias`. Only the
first two words of each command and the module's path are kept. A module is a `.nu` file in a
directory or in a directory inside it. Where two declare a command, the earlier directory wins,
and then the module named after the command (`git-completions.nu`, `git/…`). `completions` in
`$nu.data-dir` comes before the directories of the setting.

A module can add subcommands to a command another module declares, as `cargo-nextest.nu` adds
`cargo nextest` to `cargo`'s, or `git-lfs.nu` adds `git lfs`. Where two declare the same
subcommand, the one named after it (`cargo-nextest`) wins over the command's own.

A module is loaded the first time a word of the line names one of its commands that is not a
command already. A module of subcommands is loaded once the line names the subcommand after its
command, or types a word where a subcommand goes: `cargo ` and `cargo +nightly nex` load
`cargo-nextest.nu`, and `cargo build ` doesn't.

A command that is one already, as `find` is, is named only as the program, `^find`. A module
whose commands would shadow commands that are something else is loaded under its name, as
`use find-completions.nu` (without `*`) would, so `find` stays Nushell's and `^find` completes
from the module: an extern is found by the program it declares as well as by the name it is
bound under.

- While the line is edited, it is parsed on a thread of its own, over the engine state the prompt
  started with. The highlighter and the status line go on with what has landed and are painted
  again when it does; the completer waits for it. The engine state each of them reads is the
  prompt's with the parsed modules merged in, made once for each module.
- Before the line runs, the same modules are merged into the shell's engine state, and those the
  line names that were not loaded yet are parsed into it, as `use <module> *` (or `source`, for a
  script) would. A module that fails to parse is reported then, once, and left alone after.

So a session holds the modules of the commands it named, and nothing else. `fetch` in
`std/completions` downloads modules of nu_scripts into `completions` in `$nu.data-dir`:

```nushell
use std/completions
completions fetch git docker vscode
```

`generate completions` is not built in any longer. It wrote modules like these from carapace's
JSON, fish and zsh scripts, man pages and `--help` text, formats that change with the tools that
write them, so it lives in nu_scripts now, as
`custom-completions/auto-generate/generator`: `use custom-completions/auto-generate/generator *`
gives it back, with the same name and flags.

`debug complete` loads the modules of the line it completes, as the prompt would, and reads the
directories itself where no prompt has, as in a script.

## Memory

Measured with `footprint` on macOS, in a release build, right after start:

| Session | This stack | `nu` 0.116.2 |
|---|---|---|
| `nu -n` | 5 MB | 5 MB |
| 73 completion modules of nu_scripts | 38 MB | 36–39 MB |
| 91 modules, 2 916 externs | 79 MB | — |

Loading on demand, with the same 73 modules and the same config, measured in one sitting:

| Session | Footprint |
|---|---|
| the 73 modules `use`d at startup | 45 MB |
| the 73 modules as `completions.modules`, right after start | 13 MB |
| the same, once `git`, `cargo` and `docker` were completed and run | 27 MB |

Completing every extern of `git`, `cargo`, `docker`, `npm`, `gh`, `kubectl`, `rustup` and `brew`
(2 433 lines, each one completed after its command, after `--` and after `-`) adds 9 MB, and doing
it all again adds 1 MB more, as the second pass is answered from what the first kept. With
`cache.answers = 0`, the same lines take twice as long (12 s instead of 6 s).

What completion keeps is bounded:

| What | Bound | Each entry |
|---|---|---|
| Provider and pipeline rows | `cache.sources` (256) and `cache.cells` (250 000) in all, least recently used dropped | at most 2 000 rows and 100 000 cells, each string cut to 200 characters and each record to 200 columns; a cell counts twice, as a value and as the word it is read as |
| Custom completer answers | `cache.answers` (100), each for 30 s at most | one answer, as the completer returned it |
| Directory listings | 64 directories | every entry's name and whether it is a directory |
| `PATH` listing | 1 | every file name in the `PATH` directories |
| Built-in lists | hosts (30 s), processes (2 s), users and groups (5 min) | the list |
| Examples index | 1, rebuilt when commands change | the examples of every command, `@example`s included |
| History usage index | 1 | how often and how lately each command, argument and directory was used |
| Background threads | up to 4 that run providers, each ending once idle for a minute, plus one each for completion, the status line preview, history hints and, where there are modules to load on demand, two for them | a 32 MiB stack each, reserved address space of which only the pages used are resident |

Each extern is kept once: the command it declares and the call that declared it share one copy
of its declaration.

The time and memory a request takes while it is answered are bounded too, by the limits in
[Constants](#constants); nothing they size is kept.

## Debugging

- `debug complete "line|"` completes a line as Tab does and says why: how the line was read, which
  sources were asked and what each did, what matching dropped, and the score of each suggestion.
  Its `declared` field is how the externs read the line (sections, verdicts, notes on blocked and
  missing flags, and each offer with the line taking it makes); `kept` is what is cached.
- `commandline complete --input` returns the `token`, `place` and `buffer` a completer receives
  at the cursor, to try a completer by hand.
- `help <extern>` shows the signature nushell projects from the declaration, and `scope externs`
  lists them.

Both inspection commands read the whole line, right of the cursor too, and wait for slow sources
(up to 10 seconds) rather than answering without them.

## Remaining gaps

- **Reads of external programs are not traced.** A provider that runs `^git` or `^kubectl` is kept
  for `cache.untraced` (2 seconds) unless `@refresh` says otherwise. `@refresh --watch [...]` ties
  it to files.
- **Nothing is fetched ahead.** A provider runs only when a request asks for it.
- **Highlighting follows one reading.** It paints the first reading that fits, checked against
  syntax and constant tables only. `@expand` aliases are not painted, and a `script` or `remote`
  tail is painted as one argument.
- **Escapes in double quotes** are read raw when highlighting.
- **Nushell's own syntax still applies.** `(`, `{}`, `;`, `|` and `#` are nushell's and must be
  quoted on the line for `find`, `tmux` or `sed`: `find . -exec rm '{}' ';'`. Completion inserts
  them quoted.
- **Declaration checks are errors only.** There are no warnings for questionable but valid
  declarations.
- **LSP semantic tokens** skip a single token that spans a newline.

## For contributors

### Crates

| Crate | Owns |
|---|---|
| `nu-protocol` | The AST of declarations (`extern_decl.rs`: `ExternDecl`, `ExternReading`, `Sequence`, `Element`, `FlagSpec`, `Spreads`, `RefreshPolicy`, `TableSource`, `Delegation`), the call-site `Slot<Flag>`, the overlay index `extern_families`, `FileReadWatcher` hooks on `EngineState`, and the shared `CompletionState`. |
| `nu-parser` | `parse_sequence/` reads `extern` bodies, sequences and route names; `parse_shape_specs.rs` reads types and `@sources`; `parse_signatures.rs` raises `ExternOnlySyntax`; `parse_def.rs` applies attributes; `known_external.rs` projects a `Signature` for `help` and `scope`; `cursor.rs` and `flow.rs` analyse the line; `flatten_block_with_externs` paints declared calls. |
| `nu-completion` | The engine, depending only on `nu-protocol` and `nu-utils`: `call_view` (spreads, `@global`, sections), `earley` (the chart over characters or words), `scan`, `rules`, `router` (routing, answers, `describe_at` for the status line), `values` (joins, version sort), `refresh` (`TableCache`, `FileReads`, `Stop`), `highlight`, `check` (what `extern --strict` reports, routed as completion routes) and `script`. Read-only `Declarations` is split from `Catalog: Declarations` so that syntax-only passes cannot run providers. |
| `nu-cmd-lang` | `attr refresh`, and the eight `extern` attributes from the `extern_attrs!` macro (`core_commands/attr/extern_attrs.rs`). |
| `nu-cli` | `completions/declared.rs` (`NuCatalog`), `tables.rs` (the table cache's runs), `host.rs` (`EvalPool`, `LatestSlot`), `data.rs` (value completions and their bounds), `language.rs` (completion inside declarations), `cache.rs` (`CompletionCache`), `on_demand.rs` (`OnDemand`, the modules loaded as lines name them), `NuCompleter`, `NuPanel`, `NuStatusLine`, `NuHinter`, `debug complete`. |
| `nu-lsp` | Hover, go-to-definition and semantic tokens for declarations, and file completion through `nu-cli`. |
| `nu-std` | `std/completions`: `ssh-hosts`, `ssh-target`, `delegate`, `fetch` and the `ssh` extern. |

### Request flow

1. A call whose head names an extern family in scope is routed through `nu-completion`. An
   extern is in the family of the first word it is bound under (`git`, or `myps` for
   `use ps.nu as myps`) and of the program it declares, so `use git-completions.nu` without `*`
   completes the program `git` too.
2. The router builds `CallView`s (splicing `...type` spreads as needed) and scans the whole call,
   right of the cursor too, across nesting and delegation.
3. Table sources ask the session's `TableCache`. Missing or invalidated sources are started by
   `tables::fetch`, run on the `EvalPool` (`is_interactive = false`, hooks off, stdin closed,
   output captured, bounded by `data::bounded`), and share one foreground wait; later results
   stream into the open menu (`STREAMED = 4` updates, 50 ms apart).
4. `RequestId`s and `RequestKind` (`Editor` or `Script`) decide what a newer request cancels:
   `Stop` interrupts the evaluation and kills the programs it started (`killpg` on Unix).

### Constants

| Limit | Value | Constant |
|---|---|---|
| Work of reading a call, to highlight or check it / to answer for it | 20 000 / 200 000 chart items and grammar symbols, all parses and grammars of the call together | `earley::Reader::REPAINT` / `ANSWER` |
| Foreground wait, editor / script | 100 ms / 10 s | `tables::FOREGROUND`, `tables::RUN_LIMIT` |
| Longest provider run | 10 s | `tables::RUN_LIMIT` |
| TTL of untraced, external and failed sources | `cache.untraced` (2 s) | `CompletionCacheConfig::untraced` |
| Provider workers | 4 (32 MiB stack), ending after a minute idle | `host::EVAL_WORKERS`, `completions::EVALUATION_STACK_SIZE`, `host::IDLE` |
| Kept sources / cells | `cache.sources` / `cache.cells` (256 / 250 000, LRU) | `TableCache::set_limits`, defaults `refresh::shelf::CAPACITY`, `CELLS` |
| Traced file reads per run | 64 | `refresh::reads::TRACED_READS` |
| Entries of a watched directory | 2 048 | `refresh::reads::DIRECTORY_ENTRIES` |
| Streamed updates per editor request | 4, 50 ms slices | `completer::STREAMED`, `STREAM_SLICE` |
| Rows / values of a kept source | 2 000 / 100 000 | `data::ROWS`, `data::CELLS` |
| Rows / cells of a table in `nu-completion` | 4 096 / 100 000 | `table::MAX_ROWS`, `table::MAX_CELLS` |
| Spreads followed / spliced elements | 4 096 / 4 096 | `Spreads::BUDGET`, `call_view::MAX_SPLICED_ELEMENTS` |
| Readings of mixed groups / per parse | 64 / 32 | `call_view::BODY_VARIANTS`, `earley::MAX_READINGS` |
| Input length | 4 096 bytes of a word or words of a call | `earley::MAX_INPUT` |
| Delegation depth | 8 | `router::MAX_DEPTH` |
| Custom answers / directory listings | `cache.answers` (100) / 64 | `CompletionCacheConfig::answers`, `cache::LISTINGS` |
| A module read for its commands / waited for | 4 MiB / 5 s | `on_demand::MAX_MODULE`, `on_demand::PATIENCE` |
