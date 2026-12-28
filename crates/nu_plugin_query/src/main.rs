use nu_plugin::{MsgPackSerializer, serve_plugin};
use nu_plugin_query::Query;

fn main() {
    serve_plugin(&Query {}, MsgPackSerializer {})
}
