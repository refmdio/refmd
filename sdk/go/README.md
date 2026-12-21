# RefMD Go / TinyGo Plugin SDK (`github.com/refmdio/refmd/sdk/go`)

```go
package main

import refmd "github.com/refmdio/refmd/sdk/go"

func init() {
	refmd.Register(func(method string, params map[string]any) (any, error) {
		switch method {
		case "plugin.activate":
			refmd.Log("Go plugin activated!")
			return nil, nil
		case "command.run":
			_ = refmd.Notify("Hello", "From Go Micro-WASI!")
			return map[string]any{"ok": true}, nil
		default:
			return nil, refmd.NewError("not_found", "unknown method: "+method)
		}
	})
}

func main() {}
```

### Build & Test

- **Standard Go (Go 1.24+, full stdlib, ~4.5 MB)**:
  `GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o dist/raw.wasm .`
- **TinyGo (~150–300 KB)**:
  `tinygo build -target=wasip1 -buildmode=c-shared -no-debug -o dist/raw.wasm .`
- **Unit tests** (covers all 34 typed host API wrappers in `host.go` and the `pack` package):
  `go test ./...`
