//go:generate sh -c "GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o dist/raw.wasm . && go run ./cmd/pack -in dist/raw.wasm -out dist/go.wasm"

package main

import (
	refmd "github.com/refmdio/refmd/sdk/go"
)

func init() {
	refmd.Register(func(method string, _ map[string]any) (any, error) {
		switch method {
		case "plugin.activate":
			refmd.Log("Go Micro-WASI plugin activated!")
			return nil, nil
		case "command.run":
			_ = refmd.Notify("Go Plugin", "Hello from Go Micro-WASI plugin!")
			return map[string]any{"ok": true}, nil
		default:
			return nil, refmd.NewError("not_found", "unknown method: "+method)
		}
	})
}

func main() {}
