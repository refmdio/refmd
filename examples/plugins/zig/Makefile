ZIG ?= zig
PYTHON ?= python3
OUT ?= dist/zig.wasm

.PHONY: all clean

all: $(OUT)

dist/raw.wasm: src/main.zig
	mkdir -p dist
	$(ZIG) build-exe src/main.zig -target wasm32-wasi -fno-entry -rdynamic -O ReleaseSmall -femit-bin=dist/raw.wasm

$(OUT): dist/raw.wasm manifest.json
	$(PYTHON) tools/pack.py dist/raw.wasm $(OUT)

clean:
	rm -rf dist
