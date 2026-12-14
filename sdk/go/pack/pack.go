// Package pack appends RefMD custom sections (`refmd-plugin`, `refmd-locales`,
// `refmd-templates`, `refmd-style`, `refmd-script`) to any core WebAssembly module.
package pack

import (
	"encoding/json"
	"errors"
)

func isRefmdSection(name string) bool {
	switch name {
	case "refmd-plugin", "refmd-templates", "refmd-style", "refmd-locales", "refmd-script":
		return true
	default:
		return false
	}
}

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

func decodeLEB128(src []byte, offset int) (uint32, int, error) {
	var value uint32
	var shift uint
	for i := offset; i < len(src); i++ {
		b := src[i]
		value |= uint32(b&0x7f) << shift
		if b&0x80 == 0 {
			return value, i + 1, nil
		}
		shift += 7
		if shift > 35 {
			return 0, 0, errors.New("invalid LEB128 in WebAssembly module")
		}
	}
	return 0, 0, errors.New("truncated LEB128 in WebAssembly module")
}

// StripRefmdSections removes any existing `refmd-*` custom sections from `wasm`
// so repeated calls to Pack are idempotent.
func StripRefmdSections(wasm []byte) ([]byte, error) {
	if len(wasm) < 8 || wasm[0] != 0x00 || wasm[1] != 'a' || wasm[2] != 's' || wasm[3] != 'm' {
		return nil, errors.New("invalid WebAssembly module header")
	}
	out := make([]byte, 0, len(wasm))
	out = append(out, wasm[:8]...)
	offset := 8
	for offset < len(wasm) {
		sectionStart := offset
		sectionID := wasm[offset]
		offset++
		payloadLen, payloadStart, err := decodeLEB128(wasm, offset)
		if err != nil {
			return nil, err
		}
		sectionEnd := payloadStart + int(payloadLen)
		if sectionEnd > len(wasm) || sectionEnd < payloadStart {
			return nil, errors.New("truncated section in WebAssembly module")
		}
		keep := true
		if sectionID == 0x00 {
			nameLen, nameStart, err := decodeLEB128(wasm, payloadStart)
			if err == nil && nameStart+int(nameLen) <= sectionEnd {
				name := string(wasm[nameStart : nameStart+int(nameLen)])
				if isRefmdSection(name) {
					keep = false
				}
			}
		}
		if keep {
			out = append(out, wasm[sectionStart:sectionEnd]...)
		}
		offset = sectionEnd
	}
	return out, nil
}

// Pack appends the provided RefMD sections to `wasm`, replacing any existing
// `refmd-*` custom sections so re-packing is idempotent.
func Pack(wasm []byte, opts Options) ([]byte, error) {
	if len(wasm) < 8 || string(wasm[:4]) != "\x00asm" {
		return nil, errors.New("input is not a WebAssembly module")
	}
	if len(opts.ManifestJSON) == 0 || !json.Valid(opts.ManifestJSON) {
		return nil, errors.New("manifest JSON is missing or invalid")
	}
	clean, err := StripRefmdSections(wasm)
	if err != nil {
		return nil, err
	}
	out := AppendCustomSection(clean, "refmd-plugin", opts.ManifestJSON)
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
