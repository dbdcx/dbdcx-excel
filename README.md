# xlsx

An experimental [dbdcx](https://github.com/dbdcx/dbdc-extension-sdk) extension that reads Excel files.
The table function `read_xlsx(source, sheet, range, header)` returns the rows of a worksheet. `source` is an external
source: the database reads the files and keeps their credentials.

```
bazel build -c opt //:xlsx   # bazel-bin/xlsx.wasm
bazel test //...
```
