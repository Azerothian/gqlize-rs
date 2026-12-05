# gqlize behaviour, as specified from its source

Specifications extracted from gqlize's source at commit `1da6332` (the
conformance pin), with file:line references into that checkout. They are the
reference the Rust port implements; the conformance goldens are the proof.

| File | Covers |
| --- | --- |
| [mutations.md](mutations.md) | The mutation engine: argument order, per-entry transactions, create/update/delete/restore/select, nested relationship verbs, serial execution, errors, timestamps |
| [reads.md](reads.md) | Connections, paging, cursors, ordering, nested relationships, `required` / `include`, `node`, global ids, value serialisation |
| [filters.md](filters.md) | `where`: every operator, combinators, id decoding, include filters |
