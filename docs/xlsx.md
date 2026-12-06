# xlsx

A [dbdcx](https://github.com/dbdcx/dbdc-extension-sdk) extension that reads Excel files. The table function
`read_xlsx(url, sheet, range, header)` returns the rows of a worksheet:

1. Planning downloads the file and reads the sheet once, for the names and the types of the columns. It reads every row,
   so a text in the last row does not break a column of numbers: the column is Varchar.
2. Execution downloads the file again and emits the rows while it parses them. If the file changed in between, more rows
   are fine. Other column names, more columns or values of other types are an error.

[calamine](https://github.com/tafia/calamine) reads the files: xlsx and xlsm, not xls, xlsb or encrypted files.

## Arguments

All are strings. Those after `url` can be left out or empty.

| Argument | |
| --- | --- |
| `url` | The file, with `http` or `https`. The host has to grant its origin |
| `sheet` | The name of a worksheet, in any case. By default the first one |
| `range` | The cells, e.g. `B3:F100`, or open like `B:F`, `3:100` and `B3:F`. By default all that have a value |
| `header` | Whether the first row has the names of the columns: `true` or `false`. By default, whether it has only text |

Columns without a name are called by their letter, like in Excel. Repeated names get a number, e.g. `price_1`.

Rows without any value are skipped. Before a table with a title or notes around it, set `range`.

## Types

Excel stores numbers, texts and booleans. A number is a date if the format of its cell shows one.

| Cells of a column | Output |
| --- | --- |
| Numbers | Double |
| Texts, or values of several types | Varchar |
| Booleans | Bool |
| Dates | Date, or Timestamp if any of them has a time |
| Times without a date | Time |
| Durations, e.g. with the format `[h]:mm` | Interval |

Empty cells, empty texts and errors like `#N/A` are NULL. A column without values is Varchar. Formulas have the result that
was saved with the file.

## Limits

- The file and its texts stay in memory while the query runs. The module declares 512 MiB, but hosts can give less, by
  default 64 MiB. A file that does not fit is an error. The check reserves 2.5 times the size of the texts before their
  compression, what short texts need, so it refuses some files with long texts that would fit. Queries that run at the
  same time can still use up the memory after it.
- With 512 MiB, files of 100 MiB with numbers and of 60 to 90 MiB with texts worked; with 64 MiB, files of 8 MiB with
  texts.
- One instance reads the sheet: it is a single compressed XML document.
- There are no secrets yet, so the URL must be public or signed.
- In a browser, the server of the file must allow the origin of the page (CORS) and must not redirect.
- Only the first cell of merged cells has their value.
- Dates in ISO 8601, which Excel does not write by default, are Varchar.
- The module has no `dbdcx-manifest` section yet, the SDK has no tool to embed it.

## Build and test

`bazel build -c opt //:xlsx` builds `bazel-bin/xlsx.wasm`. `bazel test //...` runs it on the native and the browser test
host of the SDK, with rustfmt and clippy. `bazel run @dbdcx//bazel:rustfmt` formats the code.

- `unit_test` tests ranges, dates and number formats.
- `read_test` reads files that the test writes with [rust_xlsxwriter](https://github.com/jmcnamara/rust_xlsxwriter), or as
  XML for what the library does not write.
- `browser_test_chromium`, `browser_test_firefox` and `browser_test_webkit` read files from a local server. WebKit needs
  libraries of the system, see `install-webkit-libraries` in the SDK.

### How this repository uses the SDK

The SDK is the Bazel module `dbdcx`, pinned to a commit in `MODULE.bazel` and in `.github/workflows/test.yml`. Bazel reads
some things only from the root module, so this repository repeats them and has to update them with the pin:

- the Rust toolchain and the patch of rules_rust (`MODULE.bazel`, `bazel/patches/`)
- `.bazelversion`, and the flags of `.bazelrc`, e.g. for the isolated crates of the SDK

To change the SDK and the extension together, point Bazel to a local checkout in `.bazelrc.user`, which git ignores:

```
common --override_module=dbdcx=/absolute/path/to/dbdc-extension-sdk
```

Afterwards push the SDK, update the commit in both files and test without the override.
