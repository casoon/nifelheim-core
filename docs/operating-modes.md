# Operating modes *Automatik* and *Bearbeiten*

Both modes work on the same project, the same casting and the same render plan. When you switch, the selected position, job ID, revisions, approvals and open review points are kept. The user interface (Nifelheim Studio) is not part of this repository; the rules here apply to the core and the CLI.

## Rules in the core

- Every manual choice is stored as a revision (a pin with a revision number) and takes precedence for its position.
- *Automatik* (automatic) binds only unpinned targets that have exactly one candidate. Ambiguous, missing, contradictory and unknown suggestions end up as a note in `casting.json`. A pinned position is overwritten only by explicit adoption (`--adopt`).
- A discarded preview leaves the active version in place. A late result from an old job does not overwrite the current choice.
- The fingerprint of a spoken segment covers the spoken text, the effective direction, and the voice and model revision. A pause change renews only the montage; a speaker change affects only segments whose binding changed.
- Approved segments are never silently overwritten; a replacement must be named explicitly (`audiobook render --allow-replace <segment>`, `cast auto --adopt`).
- The default export is blocked while segments are unchecked, stale, faulty or not approved; an override needs a reason and is logged.

## In the CLI

| Step | Automatik | Bearbeiten |
| --- | --- | --- |
| Casting | `nifelheim cast auto` | `nifelheim cast set`, `nifelheim cast pin`, `nifelheim cast options` |
| Audiobook | `nifelheim audiobook plan`, `render --quality-check` | `audiobook select`, `approve`, `reject`, `rate` |
| Parts, passes | `nifelheim production run` | `production approve`, `update-manuscript` |
| Video | `nifelheim video auto` | `nifelheim video open`, `edit`, `retime` |

Review points appear as findings with a code and a position; the CLI then exits with code 3.

The binding contract is kept in the private planning repository. The end-to-end acceptance (one sentence re-rendered, one pause changed, restart, hash comparison) is reproduced in the core tests, but it has not been accepted by hand against a real model or in the user interface.
