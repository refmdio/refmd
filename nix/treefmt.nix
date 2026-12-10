{ ... }:
{
  perSystem =
    {
      rustToolchain,
      ...
    }:
    {
      treefmt = {
        projectRootFile = "flake.nix";
        programs = {
          nixfmt.enable = true;
          rustfmt = {
            enable = true;
            package = rustToolchain;
            edition = "2024";
          };
        };
      };
    };
}
