{ ... }:
{
  perSystem =
    {
      craneLib,
      coreCommonArgs,
      coreCargoArtifacts,
      workspaceSrc,
      pluginsSrc,
      ...
    }:
    let
      pluginsNativeArgs = {
        src = pluginsSrc;
        strictDeps = true;
        pname = "refmd-plugins-native";
        version = "0.1.0";
        cargoToml = ../plugins/Cargo.toml;
        cargoLock = ../plugins/Cargo.lock;
        cargoExtraArgs = "--manifest-path plugins/Cargo.toml";
      };

      pluginsNativeArtifacts = craneLib.buildDepsOnly pluginsNativeArgs;
    in
    {
      checks = {
        rust-fmt = craneLib.cargoFmt {
          src = workspaceSrc;
          pname = "refmd-rust-fmt";
          version = "0.0.0";
        };

        rust-clippy = craneLib.cargoClippy (
          coreCommonArgs
          // {
            pname = "refmd-rust-clippy";
            version = "0.0.0";
            cargoArtifacts = coreCargoArtifacts;
            cargoExtraArgs = "--workspace --exclude refmd-app --all-targets";
            cargoClippyExtraArgs = "-- -D warnings";
          }
        );

        rust-test = craneLib.cargoTest (
          coreCommonArgs
          // {
            pname = "refmd-rust-test";
            version = "0.0.0";
            cargoArtifacts = coreCargoArtifacts;
            cargoExtraArgs = "--workspace --exclude refmd-app";
          }
        );

        plugins-fmt = craneLib.cargoFmt {
          src = pluginsSrc;
          pname = "refmd-plugins-fmt";
          version = "0.1.0";
          cargoToml = ../plugins/Cargo.toml;
          cargoLock = ../plugins/Cargo.lock;
          cargoExtraArgs = "--manifest-path plugins/Cargo.toml";
        };

        plugins-clippy = craneLib.cargoClippy (
          pluginsNativeArgs
          // {
            pname = "refmd-plugins-clippy";
            cargoArtifacts = pluginsNativeArtifacts;
            cargoExtraArgs = "--manifest-path plugins/Cargo.toml --all-targets";
            cargoClippyExtraArgs = "-- -D warnings";
          }
        );

        plugins-test = craneLib.cargoTest (
          pluginsNativeArgs
          // {
            pname = "refmd-plugins-test";
            cargoArtifacts = pluginsNativeArtifacts;
            cargoExtraArgs = "--manifest-path plugins/Cargo.toml";
          }
        );
      };
    };
}
