# @mrlstr/schema

MIT-licensed JSON Schema 2020-12 contracts for Mr. Lister format v1.
`profile.schema.json` validates `mrlstr.toml` after TOML parsing;
`space.schema.json` validates `_space.toml` after TOML parsing;
`list.schema.json` validates `_list.toml` after TOML parsing;
`item.schema.json` validates an Item's parsed YAML front matter;
`context-entry.schema.json` validates a Context Entry's parsed YAML front matter.
`filter.schema.json` validates query requests and Pages, with `Filter`,
`SortKey`, and `GroupBy` definitions for clients. Core additionally checks
snapshot Field types, declared or indexed choices, and the total of 64 leaves.
Markdown bodies, filename/key correspondence, unique Field keys, declared custom
Field values, and Commit Template placeholders are additionally checked by core.

Core tests parse Profile, Space, and List serializer output and validate it
against their schemas, with date-time format assertions enabled. Item and Context
Entry serializer fixtures belong to ticket #9. Core also rejects unknown typed
manifest keys and whitespace-only names; opaque templates and views stay extensible.
This package supplies schemas only, with no runtime or npm dependencies.
