MOON ?= moon
PYTHON ?= python3
OUT ?= dist/moonbit.wasm
RAW ?= target/wasm/release/build/moonbit.wasm

.PHONY: all clean

all: $(OUT)

$(RAW): src/lib.mbt src/moon.pkg.json
	$(MOON) build --target wasm --release

$(OUT): $(RAW) manifest.json
	$(PYTHON) tools/pack.py $(RAW) $(OUT)

clean:
	rm -rf dist target
