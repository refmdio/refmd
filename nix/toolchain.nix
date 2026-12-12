{ inputs, lib, ... }:
{
  perSystem =
    { system, ... }:
    let
      pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ inputs.rust-overlay.overlays.default ];
      };

      # Read the pinned Rust toolchain from rust-toolchain.toml (single source of
      # truth) and add wasm32-wasip1 for protocol WASI tests.
      rustToolchain = (pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml).override {
        targets = [
          "wasm32-unknown-unknown"
          "wasm32-wasip1"
        ];
        extensions = [
          "rustfmt"
          "clippy"
          "rust-src"
        ];
      };

      craneLib = (inputs.crane.mkLib pkgs).overrideToolchain (_: rustToolchain);

      elixir = pkgs.beam29Packages.elixir_1_20;
      erlang = pkgs.beam29Packages.erlang;

      # Build tools needed by Rust crates (NIF, SQLCipher, WASM, GPUI).
      commonNativeBuildInputs =
        with pkgs;
        [
          clang
          cmake
          perl
          pkg-config
        ]
        ++ lib.optionals stdenv.hostPlatform.isLinux [
          makeWrapper
        ];

      # Libraries linked at compile time by the desktop client (GPUI) and engine.
      linuxGuiLibs = with pkgs; [
        alsa-lib
        fontconfig
        freetype
        glib
        libGL
        libxkbcommon
        openssl
        vulkan-loader
        wayland
        libx11
        libxcb
        libxcursor
        libxi
        libxrandr
        libxrender
      ];

      darwinGuiLibs = with pkgs; [
        openssl
      ];

      commonBuildInputs = if pkgs.stdenv.hostPlatform.isLinux then linuxGuiLibs else darwinGuiLibs;

      runtimeLibPath = lib.optionalString pkgs.stdenv.hostPlatform.isLinux (
        lib.makeLibraryPath (
          linuxGuiLibs
          ++ (with pkgs; [
            stdenv.cc.cc.lib
          ])
        )
      );

      # Source filter for crane: keep Cargo files plus assets, locales, CSS,
      # themes, icons, fonts, and ProVerif models used at compile/test time.
      extraAssetFilter =
        path: _type:
        (builtins.match ".*\\.(css|json|svg|ttf|otf|woff2|yml|yaml|md|html|txt|pv|sql)$" path != null)
        || (builtins.match ".*/crates/app/(assets|locales)/.*" path != null)
        || (builtins.match ".*/examples/plugins/(rust|go|ts|as|zig|c|moonbit)/.*" path != null);

      workspaceSrc = lib.cleanSourceWith {
        src = ../.;
        filter = path: type: (craneLib.filterCargoSources path type) || (extraAssetFilter path type);
      };

      pluginsSrc = lib.cleanSourceWith {
        src = ../.;
        filter =
          path: type:
          let
            rel = lib.removePrefix (toString ../. + "/") (toString path);
          in
          (
            rel == "Cargo.toml"
            || lib.hasPrefix "plugins" rel
            || lib.hasPrefix "sdk/rust" rel
            || rel == "sdk"
          )
          && ((craneLib.filterCargoSources path type) || (extraAssetFilter path type));
      };
    in
    {
      _module.args = {
        inherit
          pkgs
          rustToolchain
          craneLib
          elixir
          erlang
          commonNativeBuildInputs
          commonBuildInputs
          runtimeLibPath
          workspaceSrc
          pluginsSrc
          ;
      };
    };
}
