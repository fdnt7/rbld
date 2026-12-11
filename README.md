# rbld

[![AI:W WRITE](https://img.shields.io/badge/AI-WRITE-grey?style=flat&logoSize=auto&labelColor=13171f)](https://0rwx.com)[^ai]

A NixOS switch helper: it builds and activates a configuration with nh, commits
what changed in the source, and records what each deployment did on each host.

## What a deployment does

`rbld` on its own deploys the flake's checked out commit to the host it runs on:

1. **Catches up** with the branch's upstream, fast forwarding over anything
   another host pushed, and lists the commits it brought in. If the remote can't
   be reached, it asks whether to retry, carry on, or quit.
1. **Commits** any changes in the working tree under a placeholder message,
   after the repository's pre-commit hook accepts them. The changes must sit in
   a single [scope](#scopes) that belongs to this host.
1. **Builds** the generation with `nh os build` and shows what changes, using
   dix.
1. **Chooses** how to activate it, unless `--switch` or `--boot` says otherwise:
   a boot when the kernel, initrd, kernel modules, firmware, kernel parameters
   or switch inhibitors changed, or when a switch would restart something no
   session survives (dbus, logind, the display manager, or the units rbld runs
   under); a switch otherwise.
1. **Asks** once, and opens the editor for the commit message. The commit-msg
   hook has to accept the message before anything is activated.
1. **Activates** with `nh os switch` or `nh os boot`.
1. **Records** the deployment as a git note on the commit, under this host's own
   notes ref, and pushes the notes.

If the build fails, the answer is no, the message is abandoned, or rbld is
interrupted, the commit is undone and the changes go back to the working tree. A
message written for a deployment that didn't go through is kept and offered
again next time.

## Commands

| Command            | Does                                                                     |
| ------------------ | ------------------------------------------------------------------------ |
| `rbld [FLAKE]`     | Same as `rbld deploy`                                                    |
| `rbld deploy`      | Deploy the commit checked out, committing any changes on top of it first |
| `rbld upgrade`     | Update the flake's inputs, commit `flake.lock`, and deploy it            |
| `rbld reword`      | Reword the commit checked out (if unpushed), moving its deployment note  |
| `rbld status`      | Fetch the notes and show each host's latest deployment                   |
| `rbld check scope` | Refuse a commit whose staged changes span more than one scope            |

`upgrade` needs a clean working tree. It writes a commit message that sums up
which inputs moved, read from the lock files on either side. If nothing moved,
nothing is committed, though anything the catch up brought in still gets
deployed.

### Options

For `deploy` and `upgrade`:

- `--switch` / `--boot`: activate this way, overriding rbld's choice.
- `-y`, `--yes`: don't ask; go ahead with whatever gets built.
- `-n`, `--dry-run`: build and show what would change, then stop. It runs in a
  scratch checkout, so the working tree, the branch and the system stay as they
  were.
- `--confirm GENERATION`: go ahead without asking, but only if the build comes
  out as the generation a dry run printed (as a store path or its hash). It
  starts from the commit that dry run started from rather than fetching again,
  and refuses if head or the changes have moved since.

For `deploy` and `reword`:

- `-m`, `--message MESSAGE` or `-F`, `--file FILE` (`-` for stdin): use this
  commit message instead of opening the editor. The commit-msg hook still checks
  it.

### The flake

Every command takes the flake's repository as its last argument. If none is
given, rbld uses `$NH_OS_FLAKE`, then `$NH_FLAKE`, just as nh does.

## Without a terminal

A deployment normally asks a question and then a password prompt, so rbld
refuses to start one without a terminal unless both are handled up front:

- the question by `--yes`, `--confirm` or `--dry-run`;
- the elevation by `NH_ELEVATION_STRATEGY` (for example `run0`, which asks
  through a polkit dialog). Left to itself, sudo would prompt where nobody can
  see it.

Dry runs and `--confirm` work well together for scripts and agents. Do the dry
run, review its output, then confirm the generation it printed:

```sh
rbld -n
NH_ELEVATION_STRATEGY=run0 rbld --confirm <hash>
```

rbld also refuses to run as root, since it commits to your repository and runs
nh, which handles elevation itself.

## Scopes

A commit should cover one part of the configuration. rbld works out which part a
path belongs to from the repository layout:

| Path                             | Scope                    |
| -------------------------------- | ------------------------ |
| `hosts/<host>/**`                | that host                |
| `home/<user>/<host>.nix`         | that host (its HM entry) |
| `home/<user>/**` (anything else) | that user                |
| `nixos/**`                       | shared by every host     |
| `flake.lock`                     | the lock file            |
| anything else                    | the repository           |

`rbld deploy` refuses changes that cover more than one scope, along with changes
to another host's scope, since those are never built here. To catch mixed
commits made by hand, use `rbld check scope` as a pre-commit hook in the
configuration repository. The placeholder commit message fills in the scope when
it is a host, a user or `flake.lock`, for example
`FIXME_type(fw16): FIXME_desc`.

## Deployment notes

Each host keeps its own notes ref, `refs/notes/rebuild/<host>`, so a commit can
carry one note per host that deployed it. A note looks like this:

```text
fw16: switch to 1a2b3c4

<dix's diff of the two generations>

Host: fw16
From: 9f8e7d6
Activation: switch
Generation: /nix/store/...-nixos-system-fw16-...
Rebuilt-at: 2026-12-10T21:04:11+07:00
```

The trailers also record `Activation-reason` for every reason a boot was chosen,
plus any graphical session units the switch restarted or stopped. When a commit
builds the generation that is already in place, the note says so and records
`Activation: none`.

The notes are kept in step with the remote the branch tracks (or `origin`),
merging with what other hosts pushed. `rbld status` fetches them and shows, for
each host, what it last deployed, when, how, and how that relates to the commit
checked out.

## Installing

The flake exports a package for `x86_64-linux` and a Home Manager module:

```nix
{
  inputs.rbld.url = "github:fdnt7/rbld";

  # in your Home Manager configuration
  imports = [ inputs.rbld.homeModules.default ];
  programs.rbld.enable = true;
}
```

The package comes with dix and with completions for bash, fish and zsh. nh, nix
and git come from the system. Set `programs.nh.flake` (or `NH_FLAKE`) to point
rbld at your configuration.

## Developing

```sh
direnv allow   # or: nix develop
cargo build
cargo test
nix fmt
```

The dev shell comes from [devshell](https://github.com/fdnt7/devshell), which
also supplies the [prek](https://github.com/j178/prek) hooks in `prek.toml`.
Clippy runs with `pedantic` and `nursery` denied, and `unsafe` is forbidden.

[^ai]: Commits disclose AI use from
    [`723cf9e`](https://github.com/fdnt7/rbld/commit/723cf9e) on, by
    [ai-disclosure](https://github.com/fdnt7/devshell#ai-disclosure); earlier
    ones don't say.
