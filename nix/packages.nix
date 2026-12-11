{ lib, ... }:
{
  perSystem =
    {
      pkgs,
      craneLib,
      commonNativeBuildInputs,
      commonBuildInputs,
      runtimeLibPath,
      workspaceSrc,
      pluginsSrc,
      ...
    }:
    let
      # Official WASM plugins (plugins/Cargo.toml -> wasm32-unknown-unknown release).
      pluginsCommonArgs = {
        src = pluginsSrc;
        strictDeps = true;
        pname = "refmd-plugins-wasm";
        version = "0.1.0";
        cargoToml = ../plugins/Cargo.toml;
        cargoLock = ../plugins/Cargo.lock;
        cargoExtraArgs = "--manifest-path plugins/Cargo.toml --target wasm32-unknown-unknown";
        CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
        doCheck = false;
      };

      pluginsCargoArtifacts = craneLib.buildDepsOnly pluginsCommonArgs;

      refmd-plugins = craneLib.buildPackage (
        pluginsCommonArgs
        // {
          cargoArtifacts = pluginsCargoArtifacts;
          doNotPostBuildInstallCargoBinaries = true;
          buildPhaseCargoCommand = ''
            cargo build --manifest-path plugins/Cargo.toml --workspace --exclude refmd-plugin-sample --release --target wasm32-unknown-unknown --locked
          '';
          installPhaseCommand = ''
            mkdir -p "$out/lib/refmd/plugins"
            for wasm in plugins/target/wasm32-unknown-unknown/release/refmd_plugin_*.wasm; do
              case "$(basename "$wasm")" in
                refmd_plugin_sample.wasm) continue ;;
              esac
              cp "$wasm" "$out/lib/refmd/plugins/"
            done
          '';
        }
      );

      # Shared native workspace dependencies (excluding `app`, which pulls GPUI).
      coreCommonArgs = {
        src = workspaceSrc;
        strictDeps = true;
        nativeBuildInputs = commonNativeBuildInputs;
        buildInputs = [ pkgs.openssl ];
        OPENSSL_NO_VENDOR = 1;
      };

      coreCargoArtifacts = craneLib.buildDepsOnly (
        coreCommonArgs
        // {
          pname = "refmd-core-deps";
          version = "0.0.0";
          cargoExtraArgs = "--workspace --exclude app";
        }
      );

      refmd-cli = craneLib.buildPackage (
        coreCommonArgs
        // {
          pname = "refmd-cli";
          version = "0.0.0";
          cargoArtifacts = coreCargoArtifacts;
          cargoExtraArgs = "-p refmd-cli --bin refmd";
          doCheck = false;
          meta = {
            description = "RefMD command-line client";
            mainProgram = "refmd";
          };
        }
      );

      # Desktop GUI application (crates/app, GPUI + embedded official plugins).
      desktopCommonArgs = {
        src = workspaceSrc;
        strictDeps = true;
        pname = "refmd-desktop";
        version = "0.1.0";
        nativeBuildInputs = commonNativeBuildInputs;
        buildInputs = commonBuildInputs;
        cargoExtraArgs = "-p app --features desktop --bin desktop";
        OPENSSL_NO_VENDOR = 1;
        doCheck = false;
      };

      desktopCargoArtifacts = craneLib.buildDepsOnly desktopCommonArgs;

      refmd-desktop = craneLib.buildPackage (
        desktopCommonArgs
        // {
          cargoArtifacts = desktopCargoArtifacts;
          preBuild = ''
            mkdir -p plugins/target/wasm32-unknown-unknown/release
            cp -f ${refmd-plugins}/lib/refmd/plugins/*.wasm plugins/target/wasm32-unknown-unknown/release/
          '';
          postInstall = lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
            wrapProgram "$out/bin/desktop" \
              --prefix LD_LIBRARY_PATH : "${runtimeLibPath}"
          '';
          meta = {
            description = "RefMD desktop client";
            mainProgram = "desktop";
          };
        }
      );
    in
    {
      _module.args = {
        inherit
          coreCommonArgs
          coreCargoArtifacts
          refmd-plugins
          ;
      };

      packages = {
        default = refmd-cli;
        inherit refmd-cli refmd-desktop refmd-plugins;
      };
    };
}
