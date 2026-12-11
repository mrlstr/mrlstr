# @mrlstr/schema

MIT-licensed JSON Schema 2020-12 contracts for Mr. Lister format v1.
`list.schema.json` validates `_list.toml` after TOML parsing;
`item.schema.json` validates an Item's parsed YAML front matter;
`context-entry.schema.json` validates a Context Entry's parsed YAML front matter.
Markdown bodies, filename/key correspondence, unique Field keys, declared custom
Field values, and Commit Template placeholders are additionally checked by core.

Planned M1 core tests will parse serializer output and validate it against these
schemas, with date-time format assertions enabled. Positive round-trip fixtures
and negative reserved-key, ULID, timestamp, and type fixtures will cover the contract.
This package supplies schemas only, with no runtime or npm dependencies.
