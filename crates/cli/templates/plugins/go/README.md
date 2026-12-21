# go (Go Micro-WASI RefMD Plugin)

## Build with standard Go (Go 1.24+, ~4.5 MB, full standard library)

```sh
go mod tidy
go generate ./...
```

## Build with TinyGo (~150–300 KB, smaller binary)

If you want a much smaller `.wasm` for Web distribution and do not rely on heavy
reflection (`reflect`), build the same source with [TinyGo](https://tinygo.org/):

```sh
tinygo build -target=wasip1 -buildmode=c-shared -no-debug -o dist/raw.wasm .
go run ./cmd/pack -in dist/raw.wasm -out dist/go.wasm
```

> Note: TinyGo's `encoding/json` covers common structs/maps; if you need full
> reflection or large standard-library packages, prefer standard Go `GOOS=wasip1`.
