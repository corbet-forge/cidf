# Nix packaging of cfrg: the binary `cfrg` and a small NixOS module. cfrg-serve is built and released by the cidh repository.
# The workspace is read as it is (Cargo.lock beside this file; the crates of this repository come from the tree beside cfrg/); no import from derivation. Every git dependency needs its hash
# below: when a locked commit moves, set the hash to lib.fakeHash once and copy the one Nix reports.
{
  description = "cfrg: the forge bridge";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f s nixpkgs.legacyPackages.${s});
      rev = self.rev or "unversioned"; # a dirty tree builds as "unversioned", like a local cargo build
      mk = pkgs: { pname, package, extraNative ? [ ] }:
        pkgs.rustPlatform.buildRustPackage {
          inherit pname;
          version = "0.5.10-${builtins.substring 0 8 rev}";
          src = self.sourceInfo;
          cargoRoot = "cfrg";
          buildAndTestSubdir = "cfrg";
          cargoLock = {
            lockFile = ./Cargo.lock;
            outputHashes."cevt-0.1.0" = "sha256-4h1vgY5TAsuorLs7AbCxXGSCL88XmdU9BBot5ggjt6w=";
            outputHashes."cfrg-relay-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrga-0.5.5" = "sha256-zAlqyaQ1Ryis2Gk5+29b0r/iDVXhrFi07gOEL/ayQPo=";
            outputHashes."cfrgbridge-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgc-0.5.5" = "sha256-6MK9k6xG2mJbdkdhZ74G9/C7TnzNdotuGj4JNdjjcEc=";
            outputHashes."cfrgg-0.5.5" = "sha256-WF4LV7q9zj6ipvv38SznLbNm+nZ+Tfe7mdKOH2bUDbU=";
            outputHashes."cfrgg-0.5.6" = "sha256-jYri5heqm+D3J7f6yf5gz2wYBUQaU/GdqItQRSaMNIM=";
            outputHashes."cfrgh-0.5.5" = "sha256-CZup/h7ZuLAo7O/UdbLGjKJaPn/APgArEvocwdR/aVc=";
            outputHashes."cfrgi-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgl-0.5.5" = "sha256-j2w0sNp4UUsZoeVabhWx9+1hWpz2SgpzjREGjgx/fZE=";
            outputHashes."cfrgnative-0.5.5" = "sha256-PfQR1i29oDjIatT71nN0CR2uv8XVaYEtrduMBWG4jhA=";
            outputHashes."cfrgp-0.5.5" = "sha256-PfQR1i29oDjIatT71nN0CR2uv8XVaYEtrduMBWG4jhA=";
            outputHashes."cfrgq-0.5.5" = "sha256-qx+sMphP1ldp6HmrHWbRqCL8ZJIY4ztVQXTDWGRTR0c=";
            outputHashes."cfrgr-0.5.5" = "sha256-INdLkJmkpXeKP6ZbdE0MOvlJdNAx8yAtU2NQeGqjPLI=";
            outputHashes."cfrgu-0.5.5" = "sha256-ubYinnQgQTW42WUHLiwbfn26QhTqN/3niZa6K7vyJpo=";
            outputHashes."cqlt-0.1.0" = "sha256-OfQ2l0k3U5a7oBrXpqeZTOlD3etr0T7VgS0DoNz0o8E=";
          };
          cargoBuildFlags = [ "-p" package ];
          env = pkgs.lib.optionalAttrs (self ? rev) { CFRG_SOURCE_REVISION = self.rev; };
          nativeBuildInputs = [ pkgs.pkg-config pkgs.cmake ] ++ extraNative;
          dontUseCmakeConfigure = true;
          preBuild = "unset AWS_LC_SYS_USE_SYSTEM"; # newer nixpkgs hooks demand a system AWS-LC; aws-lc-sys builds its own copy
          doCheck = false; # the repository's own CI runs the tests
          passthru = { inherit rev; };
          meta = { mainProgram = pname; license = pkgs.lib.licenses.lgpl3Only; };
        };
    in
    {
      packages = forAll (system: pkgs:
        let
          cfrg = mk pkgs { pname = "cfrg"; package = "cfrg-cli"; }; # cmake: aws-lc-sys may build with it
        in
        {
          inherit cfrg;
          default = cfrg;
        });

      # `programs.cfrg.enable` puts cfrg on the system path; services are the deployer's own configuration.
      nixosModules.default = { config, lib, pkgs, ... }: {
        options.programs.cfrg.enable = lib.mkEnableOption "the cfrg command line";
        config = lib.mkIf config.programs.cfrg.enable {
          environment.systemPackages = [ self.packages.${pkgs.stdenv.hostPlatform.system}.cfrg ];
        };
      };
    };
}
