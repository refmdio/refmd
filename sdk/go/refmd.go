// Package refmd provides the Go and TinyGo Micro-WASI plugin SDK for RefMD.
//
// Build plugins with Go 1.24+:
//
//	GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o dist/raw.wasm .
//
// Or with TinyGo for smaller Web binaries (~150-300 KB):
//
//	tinygo build -target=wasip1 -buildmode=c-shared -no-debug -o dist/raw.wasm .
package refmd

import (
	"encoding/json"
	"fmt"
	"os"
)

// Error is a structured plugin or host error returned over the RefMD JSON ABI.
type Error struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

func (e *Error) Error() string {
	return fmt.Sprintf("[%s] %s", e.Code, e.Message)
}

// NewError creates a structured plugin error (`denied`, `invalid`, `not_found`, `limit`, or `failed`).
func NewError(code, message string) *Error {
	return &Error{Code: code, Message: message}
}

// Handler handles one RefMD client request and returns a JSON-serializable result or error.
type Handler func(method string, params map[string]any) (any, error)

var registeredHandler Handler

// Register registers the plugin's request handler. Call this from `init()` or `main()`.
func Register(h Handler) {
	registeredHandler = h
}

// Log writes a diagnostic line to Micro-WASI stderr (captured in Settings -> Plugins).
func Log(format string, args ...any) {
	fmt.Fprintf(os.Stderr, format+"\n", args...)
}

// Call invokes a RefMD host function and decodes its JSON result.
func Call(method string, params any) (any, error) {
	if params == nil {
		params = map[string]any{}
	}
	payload, err := json.Marshal(map[string]any{
		"method": method,
		"params": params,
	})
	if err != nil {
		return nil, err
	}
	rawReply := invokeHost(payload)
	var envelope struct {
		Result any    `json:"result"`
		Error  *Error `json:"error"`
	}
	if err := json.Unmarshal(rawReply, &envelope); err != nil {
		return nil, NewError("failed", err.Error())
	}
	if envelope.Error != nil {
		return nil, envelope.Error
	}
	return envelope.Result, nil
}

// Notify shows a user notification (requires the `notifications` capability).
func Notify(title, body string) error {
	params := map[string]any{"title": title}
	if body != "" {
		params["body"] = body
	} else {
		params["text"] = title
	}
	_, err := Call("notifications.show", params)
	return err
}

// Dispatch decodes an incoming JSON request, runs the registered handler, and returns the encoded JSON reply.
func Dispatch(raw []byte) []byte {
	var req struct {
		Method string         `json:"method"`
		Params map[string]any `json:"params"`
	}
	if err := json.Unmarshal(raw, &req); err != nil {
		return encodeError("invalid", err.Error())
	}
	if registeredHandler == nil {
		return encodeError("failed", "no handler registered with refmd.Register")
	}
	res, err := registeredHandler(req.Method, req.Params)
	if err != nil {
		if pe, ok := err.(*Error); ok {
			return encodeError(pe.Code, pe.Message)
		}
		return encodeError("failed", err.Error())
	}
	out, err := json.Marshal(map[string]any{"result": res})
	if err != nil {
		return encodeError("failed", err.Error())
	}
	return out
}

func encodeError(code, message string) []byte {
	out, _ := json.Marshal(map[string]any{
		"error": Error{Code: code, Message: message},
	})
	return out
}
