{ inputs, lib, ... }:
{
  perSystem =
    {
      pkgs,
      system,
      rustToolchain,
      elixir,
      erlang,
      commonNativeBuildInputs,
      commonBuildInputs,
      runtimeLibPath,
      ...
    }:
    let
      basePackages =
        commonNativeBuildInputs
        ++ commonBuildInputs
        ++ [
          rustToolchain
          elixir
          erlang
          pkgs.postgresql_19
          pkgs.cargo-deny
          pkgs.wasmtime
          pkgs.git
          pkgs.curl
          pkgs.openssl
          pkgs.nixfmt
        ]
        ++ lib.optionals pkgs.stdenv.hostPlatform.isLinux [
          pkgs.inotify-tools
        ];

      baseEnv = {
        RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
        OPENSSL_NO_VENDOR = "1";
        ERL_AFLAGS = "-kernel shell_history enabled";
      }
      // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        LD_LIBRARY_PATH = runtimeLibPath;
      };
    in
    {
      devShells = {
        default = pkgs.mkShell {
          name = "refmd-dev";
          packages = basePackages;
          env = baseEnv;
          shellHook = ''
            export MIX_HOME="''${MIX_HOME:-$PWD/.nix-mix}"
            export HEX_HOME="''${HEX_HOME:-$PWD/.nix-hex}"
            export PATH="$MIX_HOME/bin:$MIX_HOME/escripts:$HEX_HOME/bin:$PATH"
          '';
        };

        # Formal protocol verification shell (hax + ProVerif + Lean 4 via elan).
        verify = pkgs.mkShell {
          name = "refmd-verify";
          packages =
            basePackages
            ++ [
              pkgs.proverif
              pkgs.elan
            ]
            ++ lib.optionals (inputs.hax.packages ? ${system}) [
              inputs.hax.packages.${system}.default
            ];
          env =
            builtins.removeAttrs baseEnv [ "LD_LIBRARY_PATH" ]
            // {
              REFMD_PROVERIF = "${pkgs.proverif}/bin/proverif";
              REFMD_LAKE = "${pkgs.elan}/bin/lake";
            }
            // lib.optionalAttrs (inputs.hax.packages ? ${system}) {
              REFMD_HAX = "${inputs.hax.packages.${system}.default}/bin/cargo-hax";
            };
        };
      };
    };
}
