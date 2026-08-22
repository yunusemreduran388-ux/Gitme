   █████████   ███   █████                            
  ███▒▒▒▒▒███ ▒▒▒   ▒▒███                             
 ███     ▒▒▒  ████  ███████   █████████████    ██████ 
▒███         ▒▒███ ▒▒▒███▒   ▒▒███▒▒███▒▒███  ███▒▒███
▒███    █████ ▒███   ▒███     ▒███ ▒███ ▒███ ▒███████ 
▒▒███  ▒▒███  ▒███   ▒███ ███ ▒███ ▒███ ▒███ ▒███▒▒▒  
 ▒▒█████████  █████  ▒▒█████  █████▒███ █████▒▒██████ 
  ▒▒▒▒▒▒▒▒▒  ▒▒▒▒▒    ▒▒▒▒▒  ▒▒▒▒▒ ▒▒▒ ▒▒▒▒▒  ▒▒▒▒▒▒  
                                                      
                                                      
                                                      
                                                
                                                

A small, from-scratch version control system written in Rust. It stores content the same way Git does internally — a content-addressable object store with blobs, trees, and commits, SHA-1 hashed and zlib-compressed on disk — but with a much smaller surface area and a scripting layer for repeatable repo setup.

This is not meant to replace Git. It's a learning project / experiment in building a VCS engine from first principles: what does it actually take to get content-addressable storage, a staging area, and a commit DAG working correctly, with real tests proving it.

## Why build this

Git's internals are well documented but rarely implemented from scratch outside of toy tutorials that skip the boring-but-important parts — atomic writes, proper error handling, path portability across platforms. I wanted something I could reason about completely: every byte on disk, every hash, every edge case in the index parser.

The `gitmescript` piece came out of a separate annoyance: setting up a new repo with the same remote and ignore patterns every time got old. It's deliberately tiny — three instructions, no control flow — because it's solving one specific problem, not trying to be a general config language.

## Install

You need Rust (1.75+, though newer is recommended — see the note below).

```bash
git clone <this-repo>
cd gitme
cargo build --release
```

The binary ends up at `target/release/gitme`. Copy it somewhere on your `PATH` if you want to run `gitme` from anywhere:

```bash
sudo cp target/release/gitme /usr/local/bin/
```

**A note on the Rust version:** the CI environment I developed this in shipped Rust 1.75 by default, which is too old to resolve `clap`'s current dependency tree (a transitive dependency needs the `edition2024` cargo feature). If you hit a `feature edition2024 is required` error, update your toolchain — `rustup update` if you're on rustup, or install a newer version through your package manager.

## Usage

```bash
gitme init                      # create .gitme in the current directory
echo "hello" > file.txt
gitme add file.txt               # stage it
gitme status                     # see what's staged / untracked
gitme commit -m "First commit"
gitme log                        # walk the commit history
```

`add` works on directories too:

```bash
gitme add src/
gitme add .
```

### Ignoring files

Same idea as `.gitignore` — put patterns in `.gitmeignore` at the repo root, one per line:

```
target/
*.log
.env
```

Supports exact paths, directory prefixes, and a single leading or trailing `*` wildcard. It does not support the full gitignore grammar (no `**`, no negation with `!`) — that felt like a lot of complexity for a v0.1 tool, and the instruction set that writes to this file (`ignore` in gitmescript) only ever appends flat patterns anyway.

### gitmescript

A `.gitmescript` file lets you bootstrap a repo in one command instead of typing out init + remote config + ignore rules every time:

```
auto_init
set_remote ssh://user@host/path/to/repo
ignore target/
ignore *.log
```

Run it with:

```bash
gitme run-script .gitmescript
```

Three instructions, that's the whole language:

- `auto_init` — creates `.gitme` if it doesn't exist yet, does nothing (no error) if it already does
- `set_remote <ssh-url>` — writes the URL into `.gitme/config`. Requires an existing repo, so this needs to come after `auto_init`
- `ignore <pattern>` — appends a line to `.gitmeignore`, skipping it if that exact line is already there

Lines starting with `#` are comments. The whole file is validated before anything runs — if line 6 has a typo, nothing on lines 1–5 gets executed either. I'd rather a script fail loudly and do nothing than half-apply itself.

One thing worth knowing: `.gitmescript` itself is automatically excluded from `gitme add .` — it's project tooling, not source, so it won't accidentally end up committed alongside your actual files. You can still `gitme add .gitmescript` explicitly if you genuinely want to version it.

## What's actually implemented vs. what's stubbed

**Working:** init, add, commit, status, log, the object store, the index, gitmescript.

**Not working yet:** `push` / `pull`. `set_remote` records a URL, but there's no CLI command that uses it and no code that opens an SSH connection during normal usage. The remote sync architecture exists — there's a `RemoteTransport` trait and an `ssh2`-backed implementation behind a `remote-ssh` feature flag — but it's a client-side transport contract with no server-side counterpart. It expects to talk to commands like `gitme-remote-receive` / `gitme-remote-send` on the other end of the SSH connection, and nothing implements those yet. If you want to build that daemon, the trait in `src/remote/mod.rs` is the place to start.

The `remote-ssh` feature is off by default because `ssh2` needs a system OpenSSL and libssh2 install, which isn't something every environment has. Turn it on with:

```bash
cargo build --release --features remote-ssh
```

## How it's laid out

```
src/
  object/        blob, tree, commit — the DAG node types
  store.rs        content-addressable object store (hash, zlib compress, write to .gitme/objects/xx/...)
  index.rs        staging area (BTreeMap<PathBuf, hash>)
  repo.rs          repository discovery, HEAD/refs handling
  workdir.rs       bridges the filesystem and the object model: walking dirs, building trees from the index
  script.rs        gitmescript parser + interpreter
  remote/          RemoteTransport trait + the ssh2 stub
  commands.rs      what each CLI subcommand actually does
  cli.rs            clap argument definitions
  main.rs           entry point
```

Objects are stored exactly the way Git stores them — `<type> <size>\0<content>`, SHA-1'd, zlib-compressed, sharded into `objects/<first 2 hex chars>/<remaining 38>`. If you're curious, you can decompress one by hand and check:

```bash
python3 -c "
import zlib
print(zlib.decompress(open('.gitme/objects/xx/yyyy...', 'rb').read()))
"
```

## Testing

```bash
cargo test                          # unit + integration tests
cargo test --features remote-ssh    # same, with the ssh2 code path included
cargo clippy --all-targets -- -D warnings
```

The integration tests in `tests/` actually spawn the compiled binary and drive it like a user would, rather than calling internal functions directly — that's what catches CLI-layer bugs (argument parsing, exit codes) that unit tests miss.

## License

apache 2.0
