// escalate.rhai — a LISTENER script attached to a grid widget.
//
// Unlike a widget script (which draws a widget), a listener attaches to an
// existing grid widget via that widget's config:
//
//   { "type": "trader", "script": "escalate" }
//
// It then observes the widget's events and may return a *constrained* action.
// The ONLY outward power is `notify` — which reaches the Notices widget and the
// server notifier. A listener can never write, place an order, or arm anything
// (those paths are compiled-trusted-only and unreachable). Same sandbox as
// widget scripts, with a tighter op budget: hooks fire on every key/alert, so
// they must stay cheap — a runaway hook simply hits the cap and does nothing,
// it can never block the UI.
//
// Trust it like any script: `:widgets trust escalate`.
//
// Every hook is optional. A hook returns nothing, one action map, or an array
// of them. An action is `#{ notify: #{ severity, message } }`, severity ∈
// low | mid | high | critical.

// Fired when an alert rule on the widget matches a row.
// `alert` = #{ severity, message, row: #{ key, <column>: <cell-text>, … } }.
fn on_alert(alert) {
    // Escalate any high alert to a critical notification.
    if alert.severity == "high" {
        #{ notify: #{ severity: "critical", message: "ESCALATED: " + alert.message } }
    }
}

// Fired when a visual-mode selection is submitted (y / Enter).
// `rows` = array of row maps.
fn on_submit(rows) {
    #{ notify: #{ severity: "low", message: "submitted " + rows.len() + " row(s)" } }
}

// Fired for every key the widget receives. `row` = the cursor row map (or ()).
// Keep this cheap — it runs on each keystroke.
fn on_key(key, row) {
    // (left intentionally quiet; shown for reference)
}

// Also available: on_cursor(row)  — cursor moved onto a row
//                 on_config(cfg)  — filters/columns/highlights/alerts edited
