# Governance

This document describes how RDA is run and who decides what.

## Model

RDA is a founder-led project. The **Project Owner**, who holds the owner role
of the `rda-rs` organization on GitHub, leads the project and has the final
say on every decision: the roadmap, the design and public API, which pull
requests are merged, releases, and these documents.

This model fits a young project with one main maintainer. It will be
revisited as the project and its group of maintainers grow.

## Roles

- **Contributors** are everyone who opens issues, takes part in discussions,
  reviews code or sends pull requests. Code contributions are made under the
  [Contributor License Agreement](CLA.md).
- **Maintainers** review and merge pull requests, triage issues and help
  shape the design in the areas they look after. The Project Owner appoints
  them. On joining, a maintainer accepts the
  [Contributor License Agreement](CLA.md) for all their contributions.
- **The Project Owner** leads the project, appoints and removes maintainers,
  and holds the project's assets (see below).

## How decisions are made

- Ideas and larger changes are discussed in the open, in issues or GitHub
  Discussions, before work starts. Public API changes always start with an
  issue.
- Maintainers and contributors give their views; the Project Owner aims for
  agreement and makes the decision when there is none.
- A pull request may be declined, even when it is correct, if it does not
  fit the project's direction or scope. We try to explain why, but an
  explanation is not guaranteed.

## Becoming a maintainer

The Project Owner may invite contributors who have:

- contributed regularly for about six months;
- shown good judgement in reviews and discussions; and
- written explain-to-learn notes for, or otherwise shown a deep
  understanding of, at least one core module.

Maintainers who are inactive for a long time may be moved to emeritus status,
with thanks.

## Project assets

The Project Owner holds:

- the `rda-rs` GitHub organization and its repositories;
- the `rda` and `rda-*` crate names on crates.io;
- the project's domains, accounts and secrets;
- the RDA name and logo (see [TRADEMARKS.md](TRADEMARKS.md)); and
- the rights granted under the Contributor License Agreements.

For continuity, the organization will have a trusted second owner, crates
are owned by a team rather than one person, and no secret is tied to a single
person. If the owner role passes to someone else, or the project moves to a
foundation or company, these assets and rights pass with it.

## Open source commitment

RDA will always be available under at least one license approved by the
Open Source Initiative. The Contributor License Agreement makes this a
binding commitment for every contribution.

## Code of conduct

Everyone taking part in the project follows the
[Code of Conduct](CODE_OF_CONDUCT.md).

## Changes to this document

The Project Owner may change this document. Changes are made in public pull
requests and noted in the release notes.
