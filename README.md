# xlsx

An experimental [dbdcx](https://github.com/dbdcx/dbdc-extension-sdk) extension that reads Excel files.
The table function `read_xlsx(url, sheet, range, header)` returns the rows of a worksheet.

```
bazel build -c opt //:xlsx   # bazel-bin/xlsx.wasm
bazel test //...
```
