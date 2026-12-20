# Nix packaging of cfrg: the binaries `cfrg` and `cfrg-serve`, a container image of cfrg-serve and a small NixOS module.
# The workspace is read as it is (Cargo.lock beside this file); no import from derivation. Every git dependency needs its hash
# below: when a locked commit moves, set the hash to lib.fakeHash once and copy the one Nix reports.
{
  description = "cfrg: the forge bridge (cfrg, cfrg-serve)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f s nixpkgs.legacyPackages.${s});
      rev = self.rev or "unversioned"; # a dirty tree builds as "unversioned", like a local cargo build
      mk = pkgs: { pname, package, extraNative ? [ ] }:
        pkgs.rustPlatform.buildRustPackage {
          inherit pname;
          version = "0.5.5-${builtins.substring 0 8 rev}";
          src = self;
          cargoLock = {
            lockFile = ./Cargo.lock;
            outputHashes."cbkt-0.1.0" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."cfgj-0.1.0" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."cfrg-relay-0.5.5" = "sha256-9xaNiSeW08tVlMzKrAgwIXbFipUs7RVWv2LlDiTITME=";
            outputHashes."cfrgbridge-0.5.5" = "sha256-9xaNiSeW08tVlMzKrAgwIXbFipUs7RVWv2LlDiTITME=";
            outputHashes."cfrgf-0.5.5" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."cfrgg-0.5.5" = "sha256-r4U7yUtsgFIYyRuyrIAF3qCdVL/uRjlzgKQ7q9SKyVg=";
            outputHashes."cfrgh-0.5.5" = "sha256-lLfs1n6eOL5fgJLQ+5FEN5C1K8PZ1YwfoVZyADo3n6k=";
            outputHashes."cfrgi-0.5.5" = "sha256-9xaNiSeW08tVlMzKrAgwIXbFipUs7RVWv2LlDiTITME=";
            outputHashes."cfrgnative-0.5.5" = "sha256-lE84/+grcDWE36605F8Qc3wYjqVFooNUeJAGSN3NWcc=";
            outputHashes."cfrgp-0.5.5" = "sha256-lE84/+grcDWE36605F8Qc3wYjqVFooNUeJAGSN3NWcc=";
            outputHashes."cfrgr-0.5.5" = "sha256-xPT8Myr0CqB+nPjLP5kuy0LtkfZeXSfg+jKm2mZW93U=";
            outputHashes."cfrgu-0.5.5" = "sha256-i2idl/3f8CAEi/3RrVAR+D9j/Kv6YJcQ50DVXZnzBHw=";
            outputHashes."cfrgv-0.5.5" = "sha256-X50JIaL/0Ae0uGeSbKHCgs+6eA73RMqCOFOttGZcbOc=";
            outputHashes."cghb-0.1.0" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."cglb-0.1.0" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."cidf-0.1.0" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
            outputHashes."clmr-0.5.5" = "sha256-Tqd+rKmiuSCmyQSp3w6WwqtM5BjoWxydbQL7Y5hCo88=";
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
          cfrg-serve = mk pkgs { pname = "cfrg-serve"; package = "cfrg-serve"; };
        in
        {
          inherit cfrg cfrg-serve;
          default = cfrg;
          # The receiver image: the binary and the CA bundle, nothing else.
          cfrg-serve-image = pkgs.dockerTools.buildLayeredImage {
            name = "cfrg/cfrg-serve";
            tag = builtins.substring 0 8 rev;
            contents = [ cfrg-serve pkgs.cacert pkgs.dockerTools.fakeNss ];
            extraCommands = "mkdir -m 1777 tmp";
            config = {
              Env = [ "PATH=/bin" "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt" ];
              User = "65534:65534";
            };
          };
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
