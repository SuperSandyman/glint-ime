# glint-dict

Dictionary storage and import tools for Glint IME. Build with `cargo build -p glint-dict`.

- Common entry schema, UTF-8/NFKC + kana normalization, dedupe key
  `(reading, surface, pos, source)`.
- Pack storage under `$XDG_DATA_HOME/glint-ime/dict/`.
- Verified atomic import, multiple enabled packs, rollback, user dictionary
  separation, `lookup(reading) -> Vec<Entry>`.
- Mozc OSS dictionary TSV importer.
