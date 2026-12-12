// Package pack appends RefMD custom sections (`refmd-plugin`, `refmd-locales`,
// `refmd-templates`, `refmd-style`, `refmd-script`) to any core WebAssembly module.
package pack

import (
	"encoding/json"
	"errors"
)

// Options configures the custom sections to append to a WebAssembly module.
type Options struct {
	ManifestJSON []byte
	Locales      map[string]map[string]string
	Templates    map[string]string
	Style        []byte
	Script       []byte
}

func appendLEB128(dst []byte, v uint32) []byte {
	for {
		b := byte(v & 0x7f)
		v >>= 7
		if v != 0 {
			b |= 0x80
		}
		dst = append(dst, b)
		if v == 0 {
			return dst
		}
	}
}

// AppendCustomSection appends one standard WebAssembly custom section (ID 0x00).
func AppendCustomSection(wasm []byte, name string, data []byte) []byte {
	nameLen := appendLEB128(nil, uint32(len(name)))
	payloadLen := uint32(len(nameLen) + len(name) + len(data))
	out := make([]byte, 0, len(wasm)+1+5+len(nameLen)+len(name)+len(data))
	out = append(out, wasm...)
	out = append(out, 0x00)
	out = appendLEB128(out, payloadLen)
	out = append(out, nameLen...)
	out = append(out, name...)
	out = append(out, data...)
	return out
}

// Pack appends the provided RefMD sections to `wasm`.
func Pack(wasm []byte, opts Options) ([]byte, error) {
	if len(wasm) < 8 || string(wasm[:4]) != "\x00asm" {
		return nil, errors.New("input is not a WebAssembly module")
	}
	if len(opts.ManifestJSON) == 0 || !json.Valid(opts.ManifestJSON) {
		return nil, errors.New("manifest JSON is missing or invalid")
	}
	out := AppendCustomSection(wasm, "refmd-plugin", opts.ManifestJSON)
	if len(opts.Locales) > 0 {
		encoded, err := json.Marshal(opts.Locales)
		if err != nil {
			return nil, err
		}
		out = AppendCustomSection(out, "refmd-locales", encoded)
	}
	if len(opts.Templates) > 0 {
		encoded, err := json.Marshal(opts.Templates)
		if err != nil {
			return nil, err
		}
		out = AppendCustomSection(out, "refmd-templates", encoded)
	}
	if len(opts.Style) > 0 {
		out = AppendCustomSection(out, "refmd-style", opts.Style)
	}
	if len(opts.Script) > 0 {
		out = AppendCustomSection(out, "refmd-script", opts.Script)
	}
	return out, nil
}
