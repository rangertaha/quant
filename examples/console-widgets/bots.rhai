// bots.rhai — a custom bot-fleet table.
//
// Demonstrates iterating over a JSON array from a route and building one row
// per element with a stable `key` (so the console's selection survives a
// refresh — never use the row index as the key). Also shows the optional
// `on_key` hook.

fn meta() {
    #{ title: "Bots", min_w: 24, min_h: 2 }
}

fn data_needs() {
    ["/bots"]
}

fn view(data) {
    let payload = data["/bots"];
    if payload == () { return []; }

    let rows = [];
    for bot in payload.bots {
        // Tone the state: RUNNING is good, anything else is a warning.
        let state_tone = if bot.state == "RUNNING" { "ok" } else { "warn" };
        rows.push(#{
            key: bot.name,                  // stable identity, not an index
            cells: [
                bot.name,
                bot.instrument,
                #{ text: bot.state, tone: state_tone },
                #{ text: bot.position, align: "right" },
            ],
        });
    }
    rows
}

// Optional: `on_key(key)` gets a chord string (e.g. "j", "ctrl-x") when this
// widget is focused and the tile layer did not claim the key. Return
// "consumed" to swallow it or "ignored" to let it fall through. A script may
// ONLY swallow or ignore — it cannot request an effect (write/delete/order),
// by design. Here we simply swallow the vim-ish j/k so they don't bubble.
fn on_key(key) {
    if key == "j" || key == "k" { "consumed" } else { "ignored" }
}
