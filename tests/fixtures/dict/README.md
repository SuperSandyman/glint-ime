# Dictionary test fixtures

All files in this directory are **synthetic** test data created for W4. No real
Mozc dictionary data, no user input history, no personal dictionary, and no
credentials are included.

- Declared license for all synthetic fixtures: `CC0-1.0 (synthetic test fixture)`
- Declared source: `synthetic:*` labels inside the rows / `synthetic:fixture`
- Purpose: schema valid/invalid, UTF-8 rejection, duplicate/cost resolution,
  NFKC + kana normalization, Mozc TSV conversion, user namespace separation,
  corrupt/unknown-schema manifest rejection.

| File | SHA-256 |
|---|---|
| `common_invalid_utf8.tsv` | `1d5951b96b14b3db27737eae84324153c02c8bc821bb6e94238dbf5fe1eede04` |
| `common_schema_bad.tsv` | `cb746d494e55e087403857321b4a3a67381a32bfc88f1e8c3e03cec432fbb941` |
| `common_valid.tsv` | `c90a76afa8babe55bb598419a27ecdb62768bc430e05208fdb93fbb09fc52e4d` |
| `manifest_corrupt.json` | `d5f2fd489333572e81748bcbef81d657464fc87fda557ec52223cae8bef727bd` |
| `manifest_unknown_schema.json` | `470bc42c983a40ef1063ffdd886a89fb4e0e12cd76e214cd31692d937080abbe` |
| `mozc_bad_numeric.tsv` | `63e9e8219316b86072efe41cd6d33469b3771a335989e14e463e67988db48c9c` |
| `mozc_invalid_utf8.tsv` | `3477af0263f6482159ceb1b1bea1dda485e500f4cb67dccc6ea6f9ebf3c09d7c` |
| `mozc_sample.tsv` | `aaf3bd0ba29fc47d160532f6b8fdd10c12155e7e3735ee28ef2ac2487c4cdabc` |
| `mozc_too_few_columns.tsv` | `46c8b53f7b0978684b327e35d9bc4827be6117e72aa865b58cd1b77be3868ca2` |
| `user_sample.tsv` | `b76d339c20a4bc368f04ec6780333efc7740056e25d338d6f2e30ac27a426f2c` |

`mozc_sample.tsv` mimics the Mozc OSS TSV columns
`reading<TAB>left_id<TAB>right_id<TAB>cost<TAB>surface[<TAB>extra...]` with
made-up values. Real Mozc data is read-only referenced outside the repository
and converted output is kept under gitignored `artifacts/`.
