---
title: swb
description: The command line. For now, it reads these docs.
---

`swb` is Switchboard's command line. So far it has one command, [`swb docs`](docs.md), which reads these docs in a terminal. To run statements, connect an agent or use `curl`, as in [Getting started](../guide/getting-started.md#connect-an-agent).

## Install it

There are no releases yet, so build it from a checkout. You need [Rust](https://rustup.rs):

```sh
git clone https://github.com/hntrl/switchboard
cd switchboard
cargo install --locked --path crates/cli
```

That puts `swb` in `~/.cargo/bin`. To run it without installing it:

```sh
cargo run -q -p switchboard-cli -- docs
```

## Options

| option | |
| --- | --- |
| `--help`, `-h` | say what a command does and what it takes. `swb docs --help` is about `docs` |
| `--version`, `-V` | print the version |

A command that fails says why on standard error and exits with a status other than 0.
