# BLUE FREAKS tools

Reduce what people must remember, repeat, and maintain as BLUE FREAKS grows.

## Decide what belongs here

- Remove unnecessary steps first. Prefer existing SDKs and task runners. Keep a Rust CLI only for a demonstrated BLUE FREAKS need that justifies ongoing maintenance, distribution, and upgrades.
- Prototype alternatives in scratch on identical inputs. Base recommendations on observed differences. Leave unresolved product rules and preferences to the owner.
- Keep public examples and CI independent of private repositories and data. Use synthetic fixtures.

## Keep changes local

- Callers own product policy, paths, input selection, scheduling, report destinations, and version pins. Moving files alone should never require a tools release.
- Each CLI owns processing and diagnostics. Document usage, limits, and exit status in its crate README. Add only a one-line description and link to the [root index](README.md).
- Pushing to `main` releases every command whose [fingerprint](.github/fingerprints.sh) changed and reuses the published binaries of the rest. The [workflow](.github/workflows/ci.yml) picks the tag, so never add a version to a manifest. Each release lists the fingerprints in `commands.json`; callers compare them to find which commands changed. Published releases are immutable.
- Verify input coverage independently. A passing check says nothing about files the caller skipped. When changing or replacing a command, compare output and exit status on valid, missing, and malformed inputs.
