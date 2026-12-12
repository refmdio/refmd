package main

import (
	"encoding/json"
	"flag"
	"os"
	"path/filepath"
	"strings"
)

func appendLEB(dst []byte, v uint32) []byte {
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

func appendCustomSection(wasm []byte, name string, data []byte) []byte {
	nameLen := appendLEB(nil, uint32(len(name)))
	payloadLen := uint32(len(nameLen) + len(name) + len(data))
	wasm = append(wasm, 0x00)
	wasm = appendLEB(wasm, payloadLen)
	wasm = append(wasm, nameLen...)
	wasm = append(wasm, name...)
	wasm = append(wasm, data...)
	return wasm
}

func main() {
	inPath := flag.String("in", "dist/raw.wasm", "input wasm")
	outPath := flag.String("out", "dist/plugin.wasm", "output wasm")
	flag.Parse()

	wasm, err := os.ReadFile(*inPath)
	if err != nil {
		panic(err)
	}
	manifest, err := os.ReadFile("manifest.json")
	if err != nil {
		panic(err)
	}
	wasm = appendCustomSection(wasm, "refmd-plugin", manifest)

	if entries, err := os.ReadDir("locales"); err == nil {
		locales := map[string]json.RawMessage{}
		for _, e := range entries {
			if strings.HasSuffix(e.Name(), ".json") {
				raw, err := os.ReadFile(filepath.Join("locales", e.Name()))
				if err == nil {
					locales[strings.TrimSuffix(e.Name(), ".json")] = raw
				}
			}
		}
		if len(locales) > 0 {
			encoded, _ := json.Marshal(locales)
			wasm = appendCustomSection(wasm, "refmd-locales", encoded)
		}
	}
	if err := os.WriteFile(*outPath, wasm, 0o644); err != nil {
		panic(err)
	}
}
