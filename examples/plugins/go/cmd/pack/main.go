package main

import (
	"encoding/json"
	"flag"
	"os"
	"path/filepath"
	"strings"

	"github.com/refmdio/refmd/sdk/go/pack"
)

func main() {
	inPath := flag.String("in", "dist/raw.wasm", "input wasm")
	outPath := flag.String("out", "dist/go.wasm", "output wasm")
	flag.Parse()

	wasm, err := os.ReadFile(*inPath)
	if err != nil {
		panic(err)
	}
	manifest, err := os.ReadFile("manifest.json")
	if err != nil {
		panic(err)
	}
	locales := map[string]map[string]string{}
	if entries, err := os.ReadDir("locales"); err == nil {
		for _, e := range entries {
			if !strings.HasSuffix(e.Name(), ".json") {
				continue
			}
			raw, err := os.ReadFile(filepath.Join("locales", e.Name()))
			if err != nil {
				continue
			}
			var cat map[string]string
			if json.Unmarshal(raw, &cat) == nil {
				locales[strings.TrimSuffix(e.Name(), ".json")] = cat
			}
		}
	}
	out, err := pack.Pack(wasm, pack.Options{
		ManifestJSON: manifest,
		Locales:      locales,
	})
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(*outPath, out, 0o644); err != nil {
		panic(err)
	}
}
