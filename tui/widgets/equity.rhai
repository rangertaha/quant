// equity.rhai — a compact account summary.
//
// Shows how a widget declares the server data it needs (`data_needs`), reads
// that data in `view`, and tones cells by meaning (ok / warn / danger) so the
// renderer colors them via the theme.

// Optional: the widget's minimum size. Below it the tile shows a placeholder
// instead of a squashed table.
fn meta() {
    #{ title: "Account", min_w: 18, min_h: 3 }
}

// Optional: the server routes this widget reads. The console fetches and
// coalesces these; `view` receives exactly these keys in its `data` map.
fn data_needs() {
    ["/account"]
}

fn view(data) {
    let acct = data["/account"];
    // A route may not have arrived yet on the first frame — guard for it.
    if acct == () {
        return [ #{ key: "wait", cells: [#{ text: "connecting…", tone: "muted" }] } ];
    }

    let kill_tripped = acct.kill_switch == true;

    [
        #{ key: "equity", cells: [
            "equity",
            #{ text: acct.equity, align: "right", tone: "ok" },
        ]},
        #{ key: "kill", cells: [
            "kill switch",
            #{
                text: if kill_tripped { "TRIPPED" } else { "ok" },
                align: "right",
                tone: if kill_tripped { "danger" } else { "ok" },
            },
        ]},
    ]
}
