# Contributing

Thanks for looking at quant. This file covers how to build, what the checks
enforce, and the one convention that keeps the documentation honest.

## Setup

```bash
git clone https://github.com/Rangertaha/quant
cd quant
cargo build
make test        # the full test suite
```

You need Rust 1.85 or newer. There are no other required services — the whole
system runs in one process. See [docs/build/guide/quickstart.md](docs/build/guide/quickstart.md) to go
from here to a backtest.

## The gate

`make check` is what CI runs. Run it before opening a PR:

```bash
make check       # fmt + clippy + test + coverage + docs
```

It is the sum of these, each runnable on its own:

| Target | Enforces |
|---|---|
| `make fmt-check` | `cargo fmt` leaves nothing to change |
| `make clippy` | zero clippy warnings (`-D warnings`) |
| `make test` | the full test suite passes |
| `make coverage-check` | the tiered thresholds in [docs/operate/testing.md](docs/operate/testing.md) |
| `make docs-check` | the four documentation checks below |

`make help` lists every target.

## Documentation is part of the change

quant's documentation began as a specification written before the code, and
keeping the two in step is a standing effort — not an afterthought. Two rules:

**1. Every doc declares its status.** The top of each `docs/*.md` carries a
banner marking it `built`, `mixed`, or `design`, and
[docs/index.md](docs/index.md) collects them in one table. When you implement
something a doc described as design, move it to `built` (or `mixed`, flagging
the parts that remain) in the same PR. When you write ahead of the code, say so.
A reader must be able to trust a signature without reading `src/`.

**2. `make docs-check` catches drift *between documents*, not against code.**

```bash
make docs-check
```

It runs four checks:

- `docs-fences` — every ` ``` ` fence is closed
- `docs-codes` — every `NAMESPACE.CODE` referenced anywhere exists in
  [docs/reference/status-codes.md](docs/reference/status-codes.md)
- `docs-links` — every internal `.md` link resolves
- `docs-stale` — no references to renamed or removed surfaces

Its blind spot is deliberate to note: it compares documents to each other and
**never to `src/`**. A signature can pass all four checks and still describe a
trait that no longer exists. That is exactly how the docs drifted from the code
before — so if you change a public surface, grep the docs for it by hand. A
check that compares docs to `src/` is open, welcome work.

## Commits and PRs

- One logical change per commit; a message that says *why*, not just *what*.
- If a change touches a public surface, it touches the docs for it too.
- New behaviour ships with a test. The project's history is a series of "done
  when" milestones ([docs/planning/roadmap.md](docs/planning/roadmap.md)) — a milestone is done
  when its criterion is *checkable*, not when the code merely exists.

## License

Contributions are licensed under GPL-3.0-or-later, matching the project.
