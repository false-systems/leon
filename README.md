# ![trans LEON express](docs/express.svg)

**Who’s working, on what, and how far did they get?**

Leon is a native macOS app for following coding agents. Each open
[Toimija](https://github.com/false-systems/toimija) session gets a railway line.
The task is on the left. The latest thing Leon saw is on the right.
Pick a stop to see the evidence.

[First run](#first-run) · [Field guide](docs/guide.md) · [Linux reports](linux/README.md)

## Two trains at the platform

You’re looking out of a train window. The train next to you starts to move.
For a second you can’t tell which of you is leaving. Then you see the platform.

We had that feeling watching two terminals, both labelled **Codex**.
A test went red. A minute later it went green. Same test? Same agent?
Was it even the same piece of work?

Leon was an old friend by then. He’d always been there to take in events.
What he needed was a way to show us which ones belonged together.

The name is a nod to the **Trans Europ Express**, the trains that crossed
Europe from 1957, and to Kraftwerk’s *Trans-Europe Express* twenty years
later. We borrowed one idea from the railway map: **give each journey
its own line**.

## One stop back

![Leon showing Codex repairing profile loading. The selected Linux check failed, a retry passed, and review is still blocked.](docs/route.png)

*Fig. 01 / The native window, with a simulated session.*

Codex is fixing profile loading on two laptops. Click **Checks failed**:
`profile-import-on-linux` failed. The next check passed on the same commit.
But the last stop is **Review blocked**. That’s where to look next.

Click the agent to follow it again. The line can move while you’re reading
an earlier stop. **⌘C** copies what you’re looking at.

## First run

On a Mac with Git, Xcode and Rust 1.98, point Leon at a local Git checkout.
Here it watches its own:

```sh
git clone https://github.com/false-systems/leon.git
cd leon
cargo run --locked -- .
```

**Empty board?** Leon sees sessions started through Toimija. With
[Toimija](https://github.com/false-systems/toimija) and Codex installed,
open a second terminal in the same checkout and start a session:

```sh
toimija run --intent "Trace how Leon draws a failed check" -- codex
```

The intent labels the journey. Give Codex the task in its terminal.
Leon checks for sessions about every five seconds. To watch more than
one repo, pass their paths together: `cargo run --locked -- . ../my-app`.

## Where the signals come from

| Source | What you can see |
| :--- | :--- |
| [Toimija](https://github.com/false-systems/toimija) | The agent, its declared task and the repos in scope. |
| [Sykli](https://github.com/false-systems/sykli) | Checks, retries, failed tasks and review results. |
| [Vessa](https://github.com/false-systems/vessa) | Links between commits and agent sessions. |
| [Ohjaa](https://github.com/false-systems/ohjaa) | Decisions waiting for you and the knowledge already accepted. |
| Git | The current branch, commit and local changes in each checkout. |

Two agents can share a checkout. Leon puts a check on an agent’s line
only when the record names that session. A nearby commit can be useful
context without being that agent’s work.

**Local by design.** Leon reads local records, never conversations. It
runs while the window is open. No server, account or automatic sync.

[Follow workspace repos](docs/guide.md#workspace-repos) ·
[Read the map](docs/guide.md#history) ·
[Local data](docs/guide.md#local-data) ·
[Build and verify](docs/guide.md#build-and-verify)
