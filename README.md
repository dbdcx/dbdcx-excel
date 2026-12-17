<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="misc/logo/wordmark-dark-theme.svg">
    <img src="misc/logo/wordmark-light-theme.svg" alt="Database.com" width="320">
  </picture>
</p>
<p align="center"><strong>Excel Files</strong></p>

---

A [dbdcx](https://github.com/dbdcx/dbdc-extension-sdk) extension that reads Excel files:
`read_xlsx(source, sheet, range, header)` returns the rows of a worksheet. [More](docs/xlsx.md).

```sh
bazel build -c opt //:xlsx   # bazel-bin/xlsx.wasm
bazel test //...
```

`dbdcx.yaml` declares the extension. A tag `v<version>` publishes a signed release, with the workflow of the SDK.
