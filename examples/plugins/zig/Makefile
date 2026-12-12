ZIG ?= zig
REFMD ?= refmd
OUT ?= dist/zig.wasm

.PHONY: all clean

all: $(OUT)

dist/raw.wasm: src/main.zig
	mkdir -p dist
	$(ZIG) build-exe src/main.zig -target wasm32-wasi -fno-entry -rdynamic -O ReleaseSmall -femit-bin=dist/raw.wasm

$(OUT): dist/raw.wasm manifest.json
	$(REFMD) plugin pack dist/raw.wasm -o $(OUT) --manifest manifest.json --locales-dir locales

clean:
	rm -rf dist
