# Not a package: cfrg is not built by Nix (who wants the binary takes a release file, or builds it with cargo). This file only
# holds the nixpkgs revision (flake.lock) from which the release build takes Go (.ci/release-build.sh).
{
  description = "cfrg: the nixpkgs of its release build";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = _: { };
}
