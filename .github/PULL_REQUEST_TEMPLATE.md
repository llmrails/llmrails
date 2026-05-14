<!--
Thanks for contributing to llmrails!

Use a Conventional Commits-style title (e.g. `feat: add Bedrock provider`).
Describe WHY this change is needed, not just what it does.
-->

## Summary

<!-- 1-3 sentences on the user-facing change and motivation. -->

## Changes

<!-- Bullet list of notable changes. Reference files/modules touched. -->
-

## Related issues

<!-- Closes #123, refs #456. Leave blank if none. -->

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Breaking change (requires a `BREAKING CHANGE:` footer in a commit and a note in the PR body)
- [ ] Documentation only
- [ ] Refactor / chore / test

## Test plan

<!--
How did you verify this works? Include:
- New tests added (unit / integration / E2E)
- Manual repro steps if applicable
- Provider(s) tested against
-->
-

## Checklist

- [ ] `cargo fmt -- --check` passes
- [ ] `cargo clippy --all-targets --all-features --locked -- -D warnings` passes
- [ ] `cargo test` passes locally
- [ ] E2E tests pass (`pnpm -C tests test`) — if touching the request path or admin API
- [ ] Docs updated (`docs/`, `README.md`, or in-code doc comments) — if user-visible
- [ ] No secrets, API keys, or end-user prompts in commits/logs/screenshots
- [ ] Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/)
