# Works with either `zig cc` (bundled WASI libc) or wasi-sdk (`WASM_CC=/opt/wasi-sdk/bin/clang`).
WASM_CC ?= zig cc
REFMD ?= refmd
OUT ?= dist/c.wasm
CFLAGS ?= --target=wasm32-wasi -mexec-model=reactor -Os

.PHONY: all clean

all: $(OUT)

dist/raw.wasm: src/plugin.c
	mkdir -p dist
	$(WASM_CC) $(CFLAGS) src/plugin.c -o dist/raw.wasm

$(OUT): dist/raw.wasm manifest.json
	$(REFMD) plugin pack dist/raw.wasm -o $(OUT) --manifest manifest.json --locales-dir locales

clean:
	rm -rf dist
