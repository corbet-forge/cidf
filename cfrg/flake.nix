# Nix packaging of cfrg: the binary `cfrg` and a small NixOS module. cfrg-serve is built and released by the cidh repository.
# The workspace is read as it is (Cargo.lock beside this file); no import from derivation. Every git dependency needs its hash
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
          version = "0.5.7-${builtins.substring 0 8 rev}";
          src = self;
          cargoLock = {
            lockFile = ./Cargo.lock;
            outputHashes."cbkt-0.1.0" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cfgj-0.1.0" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cfrg-relay-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrga-0.5.5" = "sha256-zAlqyaQ1Ryis2Gk5+29b0r/iDVXhrFi07gOEL/ayQPo=";
            outputHashes."cfrgbridge-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgc-0.5.5" = "sha256-o34sT5w1rREQwGGalCPSC3txr9g13S0hSv7/ctU9CzE=";
            outputHashes."cfrgf-0.5.5" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cfrgg-0.5.5" = "sha256-WF4LV7q9zj6ipvv38SznLbNm+nZ+Tfe7mdKOH2bUDbU=";
            outputHashes."cfrgh-0.5.5" = "sha256-CZup/h7ZuLAo7O/UdbLGjKJaPn/APgArEvocwdR/aVc=";
            outputHashes."cfrgi-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgl-0.5.5" = "sha256-ao7TJN13ZTz+1l/BPws+d9G7rNRSLhiLUXCp06lNf/o=";
            outputHashes."cfrgnative-0.5.5" = "sha256-iupJtWT/966+HbWip0k7ir1C4LKAUW2bUColbstzfxo=";
            outputHashes."cfrgp-0.5.5" = "sha256-iupJtWT/966+HbWip0k7ir1C4LKAUW2bUColbstzfxo=";
            outputHashes."cfrgq-0.5.5" = "sha256-qx+sMphP1ldp6HmrHWbRqCL8ZJIY4ztVQXTDWGRTR0c=";
            outputHashes."cfrgr-0.5.5" = "sha256-INdLkJmkpXeKP6ZbdE0MOvlJdNAx8yAtU2NQeGqjPLI=";
            outputHashes."cfrgu-0.5.5" = "sha256-DzxPQ2MJcFtyYc1ezloveXRu0i7GGtPYEW9V5np8ReU=";
            outputHashes."cghb-0.1.0" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cglb-0.1.0" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cidf-0.1.0" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."clmr-0.5.5" = "sha256-Ol519JQl+4cl3hW4MQU7c9MJw2xma5UtCXJnkVPNvsA=";
            outputHashes."cqlt-0.1.0" = "sha256-CNoV6S+339tZGgSCU57kDc1F8r7T0RWc7Ee9nrHkf34=";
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
