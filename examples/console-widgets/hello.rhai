// hello.rhai — the smallest possible console widget plugin.
//
// A console widget plugin is a `.rhai` script placed in
//   ~/.config/quant/console/widgets/<name>.rhai
// and trusted from inside the console with `:widgets trust <name>`. Once
// trusted it appears in the add-widget picker (Ctrl-w n) as `script:<name>`.
//
// A widget is PURE and READ-ONLY: it turns server data into rows the console
// paints. It never does I/O and can never write an entity, place an order, or
// arm money — those paths are compiled-trusted-only and unreachable from a
// script (see docs/planning/console/widget-plugins.md).
//
// The only required function is `view`. Everything else is optional.

// `view(data)` returns the rows to draw. `data` is a map of the routes this
// widget asked for (see `data_needs` below) to their parsed JSON. Here we ask
// for nothing, so we just render a static greeting.
fn view(data) {
    [
        #{ key: "greet", cells: ["hello from a scripted widget"] },
        #{ key: "hint",  cells: [#{ text: "edit me in ~/.config/quant/console/widgets/", tone: "muted" }] },
    ]
}
