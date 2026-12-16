# nifelheim-core documentation

The documentation matches the code of this repository. Statements about listening quality, measurements or legal status appear only where they are backed up. None of this is legal advice.

| Page | Content |
| --- | --- |
| [installation.md](installation.md) | Requirements, building, worker, data directory |
| [offline-operation.md](offline-operation.md) | What runs offline, what needs the network, how to check |
| [model-management.md](model-management.md) | Catalogue, installation, checksums, licence status |
| [operating-modes.md](operating-modes.md) | *Automatik* (automatic) and *Bearbeiten* (edit) in the core and the CLI |
| [onml-reference.md](onml-reference.md) | ONML 1.0 (generated from the schema) |
| [typst-import.md](typst-import.md) | Reading Typst manuscripts, the `nifelheim` function set, findings |
| [check.md](check.md) | `nifelheim check`: thresholds as data, rules, export gate, release |
| [cli-reference.md](cli-reference.md) | `nifelheim` (generated from `--help`) |
| [rest-reference.md](rest-reference.md) | Local REST interface |
| [mcp-reference.md](mcp-reference.md) | Local MCP server |
| [privacy-and-rights.md](privacy-and-rights.md) | Privacy, voice rights, licence notes, open legal questions |
| [supply-chain.md](supply-chain.md) | `cargo deny`/`audit`, SBOM, NOTICE, leak check, lockfiles, reproducibility |
| [terms/](terms/) | Terms of use (German and English) |

Regenerate the generated pages: `scripts/gen-cli-reference.py` and `scripts/gen-onml-reference.py`.
