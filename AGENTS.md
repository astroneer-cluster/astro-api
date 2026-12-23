# astro-api Development Guidelines

The Git remote is `git@github.com:astroneer-cluster/astro-api.git`. Manage issues, commits, and pushes for this crate in this repository.

## Trunk-Based Development

Trunk-Based Development is the default workflow for this repository.

- Use `main` as the trunk. Integrate small, independently verifiable changes frequently and aim to integrate at least daily during active work.
- Base each short-lived branch on the current `main` and target `main` in its pull request. Aim to merge within two days, including review, and retire the branch after integration.
- Run the applicable repository checks before integrating and follow the repository's branch protection and CI requirements.
- For cross-repository changes, coordinate the integration order with the orchestrator and keep each intermediate state compatible.

[Trunk-Based Development guide](https://trunkbaseddevelopment.com/)

## Delivery Workflow

Use these steps for every repository change.

1. **Brainstorm.** Agree on the goal, scope, approach, and acceptance criteria.
2. **Record the SPEC.** Document expected behavior, deliverables, acceptance criteria, and dependencies before implementation.
3. **Track the work in GitHub.** Open or update an issue in the owning repository. Link the SPEC and, when applicable, the parent orchestrator issue. Record the GitHub issue number before starting implementation. Follow the [project workflow](#github-project-issue-management) through closure.
4. **Implement and verify.** Work on a short-lived branch based on the current `main`. Follow the repository's TDD and Tidy First practices and run the applicable checks.
5. **Open a pull request.** Target `main`, link the tracking issue, and include verification steps and results.
6. **Obtain code review.** Have someone other than the author review the pull request. Address blocking findings and rerun the applicable checks.
7. **Merge.** Merge into `main` once the required review, CI checks, and branch protection conditions are satisfied.

### GitHub Project issue management

Use the [Astroneer Cluster board](https://github.com/orgs/astroneer-cluster/projects/3/views/1) and [priority table](https://github.com/orgs/astroneer-cluster/projects/3/views/2) throughout steps 3–7.

- **Register.** For cross-repository work, add the owning issue as a GitHub sub-issue of the parent in `astroneer-cluster/orchestrator`. Open orchestrator issues and sub-issues of project items are added automatically. Verify membership for every issue. Use the issue’s **Projects** menu to add standalone child-repository issues and any missing items to Astroneer Cluster.
- **Plan.** Set `Status` to `Todo` for new work. Set `우선순위` to P0, P1 or P2 in delivery order, with P0 first. A parent used only for tracking may omit priority. Record the next action and any blocking issue references in `다음 작업 및 선행 조건`.
- **Start and review.** Move active work to `In Progress`. Refresh the next action and dependencies at review, handoff or blockage. Use `Refs` in partial PRs. Reserve `Closes` for a PR that satisfies all acceptance criteria.
- **Finish.** Record the merged PR and verification evidence in the issue. Keep it open while required checks remain. Close it when accepted and verify that the project moves it to `Done`. On reopening, restore `Todo` or `In Progress` and update the next action.

## Repository Work and Verification

See `docs/PRD.md` for service requirements and `docs/SPEC.md` for contracts. When working in the parent workspace, also consult its `AGENTS.md` and `../astroneeer-cluster/docs/SPEC.md`.

For assignments from the orchestrator involving authentication, authorization, or per-server API routing, update this directory's source, tests, and documentation. Tell the orchestrator about any new checker or router endpoints and permissions the API needs. Report changed files, effects on API contracts and permissions, and verification results.

- Use TDD. Start by testing authentication failures, per-server authorization, forwarding for allowed paths, and internal service failures. Define ports so tests can substitute checker and router adapters.
- Apply Tidy First to separate improvements to route registration and permission code from policy changes.
- Use the DDD terms caller, server ID, permission, and operation request. Follow Clean Architecture by keeping authorization decisions and route selection independent of Axum handlers and external authentication servers.
- Use design patterns suited to the problem. For example, encapsulate HTTP calls to the checker and router in adapters, and use the Strategy pattern when policy implementations need to be interchangeable. Choose patterns that clarify responsibilities and test boundaries.
- Apply Clean Code to make registered servers and allowed API paths clear in the source. Forward requests only to configured upstreams and exclude user-supplied URLs.
- Integrate with the existing user authentication system and keep sessions and tokens out of output and logs. Use separate permissions for router control and checker management.
- Run `cargo fmt --check`, `cargo test --locked`, and `cargo clippy --all-targets --locked -- -D warnings`.

## Release

Use the [astro-api release skill](.agents/skills/astro-api-release/SKILL.md) for English GitHub Release notes and the `ghcr.io/astroneer-cluster/astro-api` container. Follow the [image publication contract](docs/SPEC.md#image-publication).
