use itertools::Itertools;
use nu_engine::{command_prelude::*, nu_highlight_string};

#[derive(Clone)]
pub struct Tutor;

impl Command for Tutor {
    fn name(&self) -> &str {
        "tutor"
    }

    fn signature(&self) -> Signature {
        Signature::build("tutor")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .allow_variants_without_examples(true)
            .optional(
                "search",
                SyntaxShape::String,
                "Item to search for, or 'list' to list available tutorials.",
            )
            .named(
                "find",
                SyntaxShape::String,
                "Search tutorial for a phrase.",
                Some('f'),
            )
            .category(Category::Misc)
    }

    fn description(&self) -> &str {
        "Run the tutorial. To begin, run: tutor."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["help", "learn", "tutorial"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        tutor(engine_state, stack, call)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Begin the tutorial.",
                example: "tutor begin",
                result: None,
            },
            Example {
                description: "Search a tutorial by phrase.",
                example: "tutor --find \"$in\"",
                result: None,
            },
        ]
    }
}

fn tutor(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<PipelineData, ShellError> {
    let span = call.head;

    let search: Option<String> = call.opt(engine_state, stack, 0).unwrap_or(None);
    let find: Option<String> = call.get_flag(engine_state, stack, "find")?;
    let notes = "You can learn about a topic using `tutor` followed by the name of the topic.\nFor example: `tutor table` to open the table topic.\n\n";

    let search_space = [
        (vec!["begin"], begin_tutor()),
        (
            vec!["table", "tables", "row", "rows", "column", "columns"],
            table_tutor(),
        ),
        (vec!["cell", "cells"], cell_tutor()),
        (
            vec![
                "expr",
                "exprs",
                "expressions",
                "subexpression",
                "subexpressions",
                "sub-expression",
                "sub-expressions",
            ],
            expression_tutor(),
        ),
        (vec!["echo"], echo_tutor()),
        (vec!["each", "iteration", "iter"], each_tutor()),
        (
            vec!["var", "vars", "variable", "variables"],
            variable_tutor(),
        ),
        (vec!["block", "blocks"], block_tutor()),
        (
            vec!["conditional", "conditionals", "if", "match", "where"],
            conditional_tutorial(),
        ),
        (
            vec!["for", "loop", "loops", "while", "break", "continue"],
            for_loop_tutor(),
        ),
        (
            vec![
                "custom-command",
                "custom-commands",
                "function",
                "functions",
                "def",
            ],
            custom_command_tutor(),
        ),
        (vec!["closure", "closures"], closure_tutor()),
        (
            vec!["reduce", "fold", "aggregate", "aggregation"],
            reduce_tutor(),
        ),
        (
            vec!["pipeline-input", "pipeline-inputs", "pipeline", "pipelines"],
            pipeline_input_tutor(),
        ),
        (
            vec![
                "error-handling",
                "error",
                "errors",
                "try",
                "catch",
                "finally",
            ],
            error_handling_tutor(),
        ),
        (vec!["shorthand", "shorthands"], shorthand_tutor()),
        (
            vec!["shortcut", "shortcuts", "bashism", "bashisms"],
            bashisms_tutor(),
        ),
    ];

    if let Some(find) = find {
        let mut results = vec![];
        for search_group in search_space {
            if search_group.1.contains(&find) {
                results.push(search_group.0[0].to_string())
            }
        }

        let message = format!(
            "You can find '{find}' in the following topics:\n\n{}\n\n{notes}",
            results.into_iter().map(|x| format!("- {x}")).join("\n")
        );

        return Ok(display(&message, engine_state, stack, span));
    } else if let Some(search) = search {
        if search == "list" {
            let results = search_space.map(|s| s.0[0].to_string());
            let message = format!(
                "This tutorial contains the following topics:\n\n{}\n\n{notes}",
                results.map(|x| format!("- {x}")).join("\n")
            );
            return Ok(display(&message, engine_state, stack, span));
        }

        for search_group in search_space {
            if search_group.0.contains(&search.as_str()) {
                return Ok(display(search_group.1, engine_state, stack, span));
            }
        }
    }
    Ok(display(default_tutor(), engine_state, stack, span))
}

fn default_tutor() -> &'static str {
    "
Welcome to the Nushell tutorial!

With the `tutor` command, you'll be able to learn a lot about how Nushell
works along with many fun tips and tricks to speed up everyday tasks.

To get started, you can use `tutor begin`, and to see all the available
tutorials just run `tutor list`.

"
}

fn begin_tutor() -> &'static str {
    "
Nushell is a structured shell and programming language. One way to begin
using it is to try a few of the commands.

The first command to try is `ls`. The `ls` command will show you a list
of the files in the current directory. Notice that these files are shown
as a table. Each column of this table not only tells us what is being
shown, but also gives us a way to work with the data.

You can combine the `ls` command with other commands using the pipeline
symbol '|'. This allows data to flow from one command to the next.

For example, if we only wanted the name column, we could do:
```
ls | select name
```
Notice that we still get a table, but this time it only has one column:
the name column.

You can continue to learn more about tables by running:
```
tutor tables
```
If at any point, you'd like to restart this tutorial, you can run:
```
tutor begin
```
"
}

fn table_tutor() -> &'static str {
    r#"
The most common form of data in Nushell is the table. Tables contain rows and
columns of data. In each cell of the table, there is data that you can access
using Nushell commands.

To get the 3rd row in the table, you can use the `select` command:
```
ls | select 2
```
This will get the 3rd (note that `select` is zero-based) row in the table created
by the `ls` command. You can use `select` on any table created by other commands
as well.

You can also access the column of data in one of two ways. If you want
to keep the column as part of a new table, you can use `select`.
```
ls | select name
```
This runs `ls` and returns only the "name" column of the table.

If, instead, you'd like to get access to the values inside of the column, you
can use the `get` command.
```
ls | get name
```
This allows us to get to the list of strings that are the filenames rather
than having a full table. In some cases, this can make the names easier to
work with.

You can continue to learn more about working with cells of the table by
running:
```
tutor cells
```
"#
}

fn cell_tutor() -> &'static str {
    "
Working with cells of data in the table is a key part of working with data in
Nushell. Because of this, there is a rich list of commands to work with cells
as well as handy shorthands for accessing cells.

Cells can hold simple values like strings and numbers, or more complex values
like lists and tables.

To reach a cell of data from a table, you can combine a row operation and a
column operation.
```
ls | select 4 | get name
```
You can combine these operations into one step using a shortcut.
```
(ls).4.name
```
Names/strings represent columns names and numbers represent row numbers.

The `(ls)` is a form of expression. You can continue to learn more about
expressions by running:
```
tutor expressions
```
You can also learn about these cell shorthands by running:
```
tutor shorthands
```
"
}

fn expression_tutor() -> &'static str {
    "
Expressions give you the power to mix calls to commands with math. The
simplest expression is a single value like a string or number.
```
3
```
Expressions can also include math operations like addition or division.
```
10 / 2
```
Normally, an expression is one type of operation: math or commands. You can
mix these types by using subexpressions. Subexpressions are just like
expressions, but they're wrapped in parentheses `()`.
```
10 * (3 + 4)
```
Here we use parentheses to create a higher math precedence in the math
expression.
```
echo (2 + 3)
```
You can continue to learn more about the `echo` command by running:
```
tutor echo
```
"
}

fn echo_tutor() -> &'static str {
    r#"
The `echo` command returns the values you give it. Most of the time you
don't need it: a value on its own, like `"Hello"`, does the same thing as
`echo "Hello"`.
```
echo "Hello"
```
You can echo output. This output, if it's not redirected using a "|" pipeline
will be displayed to the screen.
```
echo 1..10
```
You can also use echo to work with individual values of a range. In this
example, `echo` will create the values from 1 to 10 as a list.
```
echo 1 2 3 4 5
```
You can also create lists of values by passing `echo` multiple arguments.
This can be helpful if you want to process these values later.

The `echo` command can pair well with the `each` command which can run
code on each row, or item, of input.

You can continue to learn more about the `each` command by running:
```
tutor each
```
"#
}

fn each_tutor() -> &'static str {
    "
The `each` command gives us a way of working with the individual elements
(sometimes called 'rows') of a list one at a time. It reads these in from
the pipeline and runs a closure on each one.
```
echo 1 2 3 | each { |it| $it + 10}
```
This example iterates over each element sent by `echo`, giving us three new
values that are the original value + 10. Here, `|it|` declares a closure
parameter named `$it` that receives each element.

You can learn more about closures by running:
```
tutor closures
```
You can also learn more about variables by running:
```
tutor variables
```
You can learn more about loops by running:
```
tutor for
```
"
}

fn variable_tutor() -> &'static str {
    "
Variables are an important way to store values to be used later. To create a
variable, you can use the `let` keyword. The `let` command will create a
variable and then assign it a value in one step.
```
let x = 3
```
Once created, we can refer to this variable by name.
```
$x
```
Nushell also comes with built-in variables. The `$nu` variable is a reserved
variable that contains a lot of information about the currently running
instance of Nushell. The `$env` variable contains the environment variables
available to the current Nushell process. The `$it` variable is the name given
to row-condition closure parameters if you don't specify one. And `$in` is the 
variable that allows you to work with all of the data coming in from the 
pipeline in one place.

"
}

fn block_tutor() -> &'static str {
    r#"
Blocks are pieces of code wrapped in curly braces `{}` that are used with
control flow commands. Unlike closures, blocks don't have parameters and
can't be passed as values. (You can learn more about closures by running
`tutor closures`)

You'll most commonly see blocks used with `if`:
```
if true { print "it's true" } else { print "it's not true" }
```
This runs the first block if the expression is true, or the second block
if the expression is false.

Blocks can also be used with loops like `while` and `for`:
```
mut x = 0
while $x < 5 {
    $x += 1
}
```
One special feature of blocks is that they can modify mutable variables
from the parent scope. For example, the `while` loop above mutates `$x`
even though it was declared outside the block.

You can learn more about loops by running:
```
tutor for
```
"#
}

fn conditional_tutorial() -> &'static str {
    r#"
Conditional commands allow you to choose which code to run based on a value or
condition.

The `if` command runs a block when its condition is true:
```
if 5 > 3 {
    print "5 is greater than 3"
}
```

You can use `else` to run a different block when the condition is false:
```
let age = 20

if $age >= 18 {
    "adult"
} else {
    "minor"
}
```

You can also chain multiple conditions with `else if`:
```
let score = 75

if $score >= 90 {
    "A"
} else if $score >= 80 {
    "B"
} else if $score >= 70 {
    "C"
} else {
    "F"
}
```

The `if` command returns a nushell value, so it can be stored in a variable or
used in a pipeline:
```
let result = if 10 > 5 { "yes" } else { "no" }
$result
```

When you have several possible values to match, the `match` command can be more
convenient. It checks a value against several patterns:
```
let number = 2

match $number {
    1 => "one",
    2 => "two",
    3 => "three",
    _ => "something else"
}
```
The `_` pattern acts as a catch-all for anything that did not match an earlier
branch.

The `match` command can also be used to unpack structured values:
```
let user = { name: "Alice", admin: true }

match $user {
    { admin: true } => "administrator",
    { admin: false } => "regular user",
    _ => "unknown"
}
```

Conditions can also be used to filter values in a pipeline with the `where`
command:
```
[1 2 3 4 5] | where $it > 2
```
This keeps only the values for which the condition is true:
```
╭───┬───╮
│ 0 │ 3 │
│ 1 │ 4 │
│ 2 │ 5 │
╰───┴───╯
```

For tables, the `where` command is particularly useful for selecting rows:
```
ls | where size > 1kb
```

You can learn more about filtering pipelines with:
```
help where
```

You can learn more about blocks, which are used by the `if` command and other
control flow commands, by running:
```
tutor blocks
```

You can also see more details about the `if` and `match` commands with:
```
help if
help match
```
"#
}

fn for_loop_tutor() -> &'static str {
    r#"
The `for` command runs a block once for each value in a list, range, or table.

The loop variable comes after `for`, and the values to loop over come after
`in`:
```
for x in 1..3 {
    print $x
}
```
This prints `1`, `2`, and `3`.

You can loop over a list of any kind of value:
```
for name in ["alice" "bob"] {
    print $"Hello, ($name)!"
}
```

When the input is a table, `for` gives you one row at a time, which makes it
easy to work with commands like `ls`:
```
for file in (ls) {
    print $file.name
}
```

If you also need the position of each item, use `enumerate`:
```
for entry in (["bob" "fred"] | enumerate) {
    print $"($entry.index): ($entry.item)"
}
```

Unlike `each`, `for` runs code for its side effects and returns nothing. When
you want to transform values into a new list, `each` is usually the better
choice:
```
[1 2 3] | each { |x| $x * 2 }
```

You can learn more about `each` by running:
```
tutor each
```

The `loop` command repeats a block until you tell it to stop with `break`:
```
mut count = 0

loop {
    $count += 1
    if $count >= 3 {
        break
    }
}
```
Be careful with `loop`: if it never reaches `break`, it runs forever.

Use `while` when you already have a condition to check:
```
mut x = 0

while $x < 3 {
    print $x
    $x += 1
}
```

Inside any of these loops, `continue` skips the rest of the current
iteration:
```
for x in 1..5 {
    if $x mod 2 == 0 {
        continue
    }
    print $x
}
```
This prints only the odd numbers.

You can use `break` and `continue` in `for`, `loop`, and `while`, but not
inside `each` or other commands that take a closure.

You can learn more about the commands in this tutorial with:
```
help for
help loop
help while
help break
help continue
```
"#
}

fn closure_tutor() -> &'static str {
    "
Closures are blocks of code you can pass to commands. They can accept
parameters and are commonly used with commands like `each`, `where`, and
`reduce`.

The parameter list is written between `|` symbols. Inside the closure, you
refer to the parameter with a `$` prefix:
```
[1 2 3] | each { |x| $x + 10 }
```

Closures can also use values from the surrounding scope:
```
let multiplier = 3
[1 2 3] | each { |x| $x * $multiplier }
```

Many commands also make the incoming pipeline value available as `$in` inside the closure.

You can continue to learn about working with pipeline input by running:
```
tutor pipeline-input
```

You can also learn about aggregating values with `reduce` by running:
```
tutor reduce
```
"
}

fn reduce_tutor() -> &'static str {
    "
The `reduce` command combines all values in a list, table, or range into a
single value from left to right using a closure.

The closure usually takes two parameters: the current element (here `it`)
first, and the accumulated result (here `acc`) second:
```
[1 2 3 4] | reduce { |it, acc| $acc + $it }
```
By default, the first element starts as the initial accumulator, and the
closure runs on each remaining element.

Because the element comes before the accumulator, parameter order matters for
non-commutative operations like subtraction:
```
[1 2 3 4] | reduce { |it, acc| $acc - $it }
```
This evaluates `(((1 - 2) - 3) - 4)` and returns `-8`.

Use `--fold` (or `-f`) to provide an explicit starting value:
```
[1 2 3 4] | reduce --fold 10 { |it, acc| $acc + $it }
```
With `--fold`, the closure runs on every element, including the first.

Without `--fold`, passing an empty list `[]` to the `reduce` command raises an
error. With `--fold`, `reduce` returns the starting value instead:
```
[] | reduce --fold 0 { |it, acc| $acc + $it }
```

Using `--fold` also lets the final result have a different type from the input
elements, such as computing an order total across table rows:
```
let orders = [[item price qty]; [apple 2 3] [bread 3 1]]
$orders | reduce --fold 0 { |row, total| $total + ($row.price * $row.qty) }
```

The accumulated value is also passed into the closure as pipeline input, so
you can omit the second parameter and operate on the accumulator directly:
```
[{a: 1} {b: 2} {c: 3}] | reduce { |it| merge $it }
```
This combines all three records into `{a: 1, b: 2, c: 3}`.

Unlike the `each` command, which transforms elements into a new list, `reduce`
collapses the input into a single value. For common operations like summing
numbers, built-in commands such as `math sum` are shorter; use `reduce` when
you need custom aggregation logic.

You can learn more about `each` and closures by running:
```
tutor each
tutor closures
```

You can learn more about the `reduce` command with:
```
help reduce
```
"
}

fn shorthand_tutor() -> &'static str {
    r#"
You can access data in a structure via a shorthand notation called a "cell path",
sometimes called a "column path". These paths allow you to go from a structure to
rows, columns, or cells inside of the structure.

Shorthand paths are made from rows numbers, column names, or both. You can use
them on any variable or subexpression.
```
$env.PWD
```
The above accesses the built-in `$env` variable, gets its table, and then uses
the shorthand path to retrieve only the cell data inside the "PWD" column.
```
(ls).name.4
```
This will retrieve the cell data in the "name" column on the 5th row (note:
row numbers are zero-based).

For tables, rows and columns don't need to come in any specific order. You can
produce the same value using:
```
(ls).4.name
```
"#
}

fn bashisms_tutor() -> &'static str {
    r#"
You can use shortcuts to quickly insert text from command history into the
input buffer.

You can use `!!` to insert the last command you entered into the input buffer.
```
!!
```
After pressing Enter, `!!` is expanded into the previous command in the input
buffer. The expanded command is not executed until you press Enter again.

You can also use `!!` as part of a larger command.
```
tutor shortcut
!! | find "shortcut"
```
The above expands `!!` into the previous command while keeping the rest of the
text in the input buffer.

You can use `!$` to insert the last spatially delimited argument from the 
previous command into the input buffer.
```
echo hello world
echo !$
```
After pressing Enter, `!$` is expanded to `world` in the input buffer. The
resulting command is not executed until you press Enter again.

You can use `!<idx>` to insert a command from the command history into the input
buffer. The index corresponds to the command's index in the history.
```
history
!5
```
After pressing Enter, `!5` is expanded to the command with history index `5` in
the input buffer.

You can use `!-<number>` to insert a command from a number of entries back in
the history into the input buffer.
```
!-5
```
After pressing Enter, `!-5` is expanded to the command from five entries back in
the history.
"#
}

fn custom_command_tutor() -> &'static str {
    r#"
Custom commands allow you to create your own commands in Nushell. You can
define a custom command using the `def` keyword.

For example, this defines a command called `greet`:
```
def greet [] {
    print "Hello!"
}
```

You can then run it just like any other command:
```
greet
```

Custom commands can also accept arguments. You define the arguments between
the square brackets:
```
def greet [name] {
    print $"Hello, ($name)!"
}
```

Now you can pass a name to the command:
```
greet "Nushell"
```

You can give arguments a type to make the expected input clearer:
```
def add [a: int, b: int] {
    $a + $b
}
```

You can also provide default values for arguments:
```
def greet [name = "world"] {
    print $"Hello, ($name)!"
}
```

You can learn more about using pipeline input with custom commands by running:
```
tutor pipeline-input
```

You can also learn about handling and creating errors by running:
```
tutor error-handling
```

You can learn more about custom commands and see additional examples by
running:
```
help def
```
"#
}

fn pipeline_input_tutor() -> &'static str {
    "
Custom commands can receive values from the pipeline. This allows you to
create commands that work naturally with other Nushell commands.

For example, this custom command takes pipeline input and doubles each value:
```
def double [] {
    each { |x| $x * 2 }
}
```

You can use it as part of a pipeline:
```
[1 2 3] | double
```

Custom commands can also access all of their pipeline input through `$in`:
```
def total [] {
    $in | math sum
}
```

This allows the custom command to work with the entire value coming through
the pipeline:
```
[1 2 3 4] | total
```

You can learn more about closures, which are commonly used when processing
pipeline data, by running:
```
tutor closures
```
"
}

fn error_handling_tutor() -> &'static str {
    r#"
When a command fails in Nushell, it raises an error and stops the current
pipeline or script. You can use `try` and `catch` to handle errors instead of
letting them stop execution.

The `try` command runs a block. If an error occurs, the `catch` closure runs
and returns a fallback value:
```
try { 1 / 0 } catch { "cannot divide by zero" }
```

If the `try` block succeeds, `catch` is skipped and the result of the `try`
block is returned:
```
try { "42" | into int } catch { 0 }
```

Because the `try` command returns a value, you can store it in a variable or
use it in a pipeline:
```
let count = try { "not a number" | into int } catch { 0 }
$count
```

The `catch` clause is optional. Using `try` by itself catches the error and
returns nothing (`null`):
```
try { 1 / 0 }
```

The `catch` closure receives a record describing the error. You can bind it to
a parameter such as `|err|` and read fields like `msg`:
```
try { 1 / 0 } catch { |err| $"Error: ($err.msg)" }
```

You can also add a `finally` closure for cleanup code that should always run,
whether the `try` block succeeds or fails:
```
try {
    1 / 0
} catch {
    "fallback"
} finally {
    print "cleanup"
}
```
This prints `cleanup` and returns `"fallback"`.

The output of `finally` is ignored. Without `catch`, the error still
propagates after `finally` runs.

When writing custom commands or scripts, you can create your own errors with
the `error make` command. For a simple error, pass a message string:
```
error make "something went wrong"
```

For clearer error messages, pass a record with `msg` and `labels` pointing to
the offending value using the `metadata` command:
```
def set-port [port: int] {
    if $port < 1 or $port > 65535 {
        error make {
            msg: "invalid port number"
            labels: [
                {
                    text: "must be between 1 and 65535"
                    span: (metadata $port).span
                }
            ]
        }
    }
    $"Using port ($port)"
}
```
Calling `set-port 0` raises an error highlighting the `0` argument, and
callers can still catch it with `try`:
```
try { set-port 0 } catch { |err| $err.msg }
```

You can learn more about closures, which `catch` and `finally` use, by running:
```
tutor closures
```

You can learn more about the commands in this tutorial with:
```
help try
help error make
```
"#
}

fn display(help: &str, engine_state: &EngineState, stack: &mut Stack, span: Span) -> PipelineData {
    let help = help.split('`');

    let mut build = String::new();
    let mut code_mode = false;

    for item in help {
        if code_mode {
            code_mode = false;

            //TODO: support no-color mode
            build.push_str(&nu_highlight_string(item, engine_state, stack, span));
        } else {
            code_mode = true;
            build.push_str(item);
        }
    }

    Value::string(build, span).into_pipeline_data()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Tutor)
    }

    #[test]
    fn display_keeps_code_without_nu_highlight() -> nu_test_support::Result {
        let span = Span::test_data();
        let shown = display("run `ls` now", &EngineState::new(), &mut Stack::new(), span);
        assert_eq!(shown.into_value(span)?.into_string()?, "run ls now");
        Ok(())
    }
}
