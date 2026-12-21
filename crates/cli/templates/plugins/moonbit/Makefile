MOON ?= moon
REFMD ?= refmd
OUT ?= dist/moonbit.wasm
RAW ?= target/wasm/release/build/moonbit.wasm

.PHONY: all clean

all: $(OUT)

$(RAW): src/lib.mbt src/moon.pkg.json
	$(MOON) build --target wasm --release

$(OUT): $(RAW) manifest.json
	mkdir -p dist
	$(REFMD) plugin pack $(RAW) -o $(OUT) --manifest manifest.json --locales-dir locales

clean:
	rm -rf dist target
