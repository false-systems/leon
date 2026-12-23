# Optional Linux snapshot report

For the **live desktop app**, follow [Linux setup](../README.md#linux-setup).
Use this separate CLI only to take a saved report to another machine.

Extract the source archive into a new folder. From the directory containing
`linux/` and `src/`, build once with Rust 1.98 and Git installed:

```sh
cargo build --locked --release --manifest-path linux/Cargo.toml --target-dir target
./target/release/leon-report linux.json ~/projects/toimija ~/projects/vessa ~/projects/sykli ~/projects/ohjaa
```

Use one checkout per Git clone. Give a new output name each time; the
command never overwrites a report. It creates a private JSON file with
the machine name, UTC timestamp, recent Git subjects and IDs, local branch
status, warnings and pending decision titles. For events carrying a shared
work ID it also records that ID, repository, timestamp, kind, status and
revision identifiers. It does not copy local work titles or session IDs.
Use the same ID with `toimija run --work-id <ID> -- codex` to continue work.
It includes the machine-wide
Ohjaa queue, not just proposals for the named checkouts. No transcripts.

The command uses local Git, Sykli and Ohjaa without fetching. Exit 0 means
the report was written without warnings. Exit 4 writes a partial report
and prints the warnings, including missing tools. Exit 1 means failure.

Copy the JSON file privately to the other computer. In Leon choose **Express → Open
Linux report…** and select it. Only a snapshot is displayed. Take any
actions on the original laptop after checking current status there.
