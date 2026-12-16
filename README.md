# xlsx

An experimental [dbdcx](https://github.com/dbdcx/dbdc-extension-sdk) extension that reads Excel files.
The table function `read_xlsx(source, sheet, range, header)` returns the rows of a worksheet. `source` is an external
source: the database reads the files and keeps their credentials.

```
bazel build -c opt //:xlsx   # bazel-bin/xlsx.wasm
bazel test //...
```

`dbdcx.toml` declares the extension: its title, description, version, functions and examples, which the build writes
into the file. A tag `v<version>` of it publishes the file, signed with an attestation of GitHub, in the release of the
tag as `dbdcx-excel-wasm32-wasip1.wasm`. Every commit of main has the file too, unsigned, as an artifact of its run of the
workflow Build. Both workflows are that of the SDK (`.github/workflows/extension.yml`).
