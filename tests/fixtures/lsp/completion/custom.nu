# a completer sees no text past the cursor: its last token ends there, and what it replaces up to there is replaced to the end of the word
def comp_with_span [token] {
  let end = $token.span.end
  [{
      value: "foo",
      span: {
          start: ($end - 1),
          end: $end,
      }
  }]
}
def cust_command [--foo: string@comp_with_span, ...rest: string@comp_with_span] { }

cust_command foo  foo --foo foo
