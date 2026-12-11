# Field-level encryption with age; credentials stay in the keychain

Secrecy belongs to the Field definition, never an individual Item. A Secret
Field value is a single-line armored `age` ciphertext in YAML front matter.
Non-secret Fields stay plaintext on `main` so `git log` and diffs remain
readable. The disposable index stores only a presence flag for Secret Fields.

Each Space has one encryption key, wrapped by a per-Profile key held in the
OS keychain. The wrapped Space key lives at `keys/<space-ulid>.age` in private
Profile state, never in the Space repository. This separates Space sharing
and revocation from the Profile's local key protection.

Agents require Reveal to obtain Secret Field plaintext. Reveal defaults to
deny and is separate from Read, Propose, and Write; none implies it.
Credentials such as tokens, passwords, and API keys are Keychain References
and never enter a Space. Encryption is for private content that must still
sync and retain history, not for credential storage.

Implementation belongs to a later milestone before sync. M1 reserves the
format and keeps Secret Field values out of the index; it does not claim
encryption is implemented.

## Considered options

Whole-space encryption breaks readable history and duplicates disk encryption.
Per-Item ad-hoc secrecy makes index safety undecidable from the List schema.
A single encryption key per Profile prevents per-Space sharing and revocation.
Using encryption for credentials leaves historical credentials behind when
they rotate, rather than keeping them outside the repository.

## Consequences

Flipping a Field to secret rewrites Items in one Batch but leaves old plaintext
in history; the UI must say so. Losing the Profile key means losing access to
Secret Fields. Reveal needs its own permission UI at M3, not a hidden expansion
of Read or Write.
