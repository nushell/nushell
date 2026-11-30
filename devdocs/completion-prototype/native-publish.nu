module original {
    export def publish [target: record<format: string, name: string>] { $target }
}
module other {
    export def publish [target: record<format: string, name: string>] { $target }
}
use original publish
alias pub = publish
