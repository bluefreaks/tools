# BLUE FREAKS tools

Reduce what people must remember, repeat, and maintain as BLUE FREAKS grows.

## Decide what belongs here

- Remove unnecessary steps first. Prefer existing SDKs and task runners. Keep a Rust CLI only for a demonstrated BLUE FREAKS need that justifies ongoing maintenance, distribution, and upgrades.
- Prototype alternatives in scratch on identical inputs. Base recommendations on observed differences. Leave unresolved product rules and preferences to the owner.
- Keep public examples and CI independent of private repositories and data. Use synthetic fixtures.

## Keep changes local

- Callers own product policy, paths, input selection, scheduling, report destinations, and version pins. Moving files alone should never require a tools release.
- Each CLI owns processing, diagnostics, and its [documented contract](README.md). Update [release packaging](.github/workflows/ci.yml) when adding, renaming, or removing a binary.
- Verify input coverage independently. A passing check says nothing about files the caller skipped. When changing or replacing a command, compare output and exit status on valid, missing, and malformed inputs.
