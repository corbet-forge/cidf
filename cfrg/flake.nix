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
            outputHashes."cbkt-0.1.0" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cfgj-0.1.0" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cfrg-relay-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrga-0.5.5" = "sha256-zAlqyaQ1Ryis2Gk5+29b0r/iDVXhrFi07gOEL/ayQPo=";
            outputHashes."cfrgbridge-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgc-0.5.5" = "sha256-6MK9k6xG2mJbdkdhZ74G9/C7TnzNdotuGj4JNdjjcEc=";
            outputHashes."cfrgf-0.5.5" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cfrgg-0.5.5" = "sha256-WF4LV7q9zj6ipvv38SznLbNm+nZ+Tfe7mdKOH2bUDbU=";
            outputHashes."cfrgh-0.5.5" = "sha256-CZup/h7ZuLAo7O/UdbLGjKJaPn/APgArEvocwdR/aVc=";
            outputHashes."cfrgi-0.5.5" = "sha256-q5htUqmUSr4trU/1zSxERaQwFUf/yKniWY2qcM+LH8A=";
            outputHashes."cfrgl-0.5.5" = "sha256-bAEmG+TJEUBUvl5rBl5+9NmL75O1cOuvxtQrIC+qnoM=";
            outputHashes."cfrgnative-0.5.5" = "sha256-kW6D6JQZHJ73mADsoyKWtab2StP4eFRsuDqoV+cqtSQ=";
            outputHashes."cfrgp-0.5.5" = "sha256-kW6D6JQZHJ73mADsoyKWtab2StP4eFRsuDqoV+cqtSQ=";
            outputHashes."cfrgq-0.5.5" = "sha256-qx+sMphP1ldp6HmrHWbRqCL8ZJIY4ztVQXTDWGRTR0c=";
            outputHashes."cfrgr-0.5.5" = "sha256-INdLkJmkpXeKP6ZbdE0MOvlJdNAx8yAtU2NQeGqjPLI=";
            outputHashes."cfrgu-0.5.5" = "sha256-+j65BHLQnGlWxOV10NLHZX4lYkp5LYsjabRyvC1ov6U=";
            outputHashes."cghb-0.1.0" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cglb-0.1.0" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cidf-0.1.0" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cidk-0.1.0" = "sha256-SKJHZz32EBFnotgB6+wOaRh2+t5hCl+UdOxZOIFB7ag=";
            outputHashes."clmr-0.5.5" = "sha256-lBdGOy6a4W1ao/093/VOe2llJF+0HVoQtx2Rzj/t2ew=";
            outputHashes."cqlt-0.1.0" = "sha256-6MK9k6xG2mJbdkdhZ74G9/C7TnzNdotuGj4JNdjjcEc=";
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
