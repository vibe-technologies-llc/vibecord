# Roadmap

The index. Every open piece of work is one entry in exactly one of the files below, filed by what
kind of work it is. **A finished entry is deleted, never ticked**, in the same commit as the change
that finishes it; git history is the record. What the entry established that the next session
needs moves into `CLAUDE.md`, a rules file or the code first. A partly done entry stays, rewritten
to say only what is left. New work found while doing something else goes into its file in the same
commit, not into a commit message.

| File | Holds |
|---|---|
| [VERIFICATION.md](VERIFICATION.md) | Built and tested against the fake upstream or curl, never seen working in the real Phoenix client. |
| [BUGS.md](BUGS.md) | Shipped behaviour that is wrong or silently incomplete: plugins that miss traffic they claim to handle. |
| [FEATURES.md](FEATURES.md) | What is not built: in-client hooks and the UI on top of them, other platforms, other gateway encodings. |
| [PERFORMANCE.md](PERFORMANCE.md) | Paths that work but cost more bandwidth, memory or latency than they should. |
| [QUALITY.md](QUALITY.md) | Structure, dependencies and checks that change no behaviour: the last C build, hosts still hard-coded in plugins, rules waiting to become a check. |

A file for another kind of work is created with its first entry and gets a row here. A file whose
last entry goes is deleted with its row; this index stays and then says there is no open work.

## Direction

vibecord must keep working across Phoenix updates without a rebuild, so it never depends on the
binary's internals, and when an update does break an assumption `vibecord doctor` names which one.
Traffic it does not understand is relayed untouched. An entry is done when it holds against the
real client, not when the code and the fake-upstream tests exist; until then it moves to
`VERIFICATION.md`.

## Entry format

```markdown
## Category

- [S] **Title.** Where it lives, what is wrong or missing, the direction to take. **Done when**
  the observable result that closes it.
- [M: blocked decision] **Title.** …
```

The bracket opens with the size of the work, its checks included:

| Size | Means |
|---|---|
| `S` | Part of a session: one module, one plugin or one live check |
| `M` | About a session: several modules, or a live check with a code change behind it |
| `L` | Several sessions: a new crate, a new injection route or iterative live work against the client |

`blocked X` after the size says the entry cannot start yet:

- `blocked decision`: the shape is open and needs the user's ruling before any patch. These are the
  entries worth putting to the user, with a recommendation.
- `blocked <title>`: another entry, named by its title, lands first.

No `blocked` means it can be picked up. Within a category, entries go in the order to do them.
