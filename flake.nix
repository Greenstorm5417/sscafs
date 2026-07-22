{
  description = "sscafs — simple SSH chat and file server (precompiled binary)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = function:
        nixpkgs.lib.genAttrs supportedSystems (
          system:
          function {
            pkgs = import nixpkgs { inherit system; };
            inherit system;
          }
        );

      # Precompiled GitHub release assets — no Rust compilation on the VPS.
      version = "1.0.0";
      release = {
        x86_64-linux = {
          url = "https://github.com/Greenstorm5417/sscafs/releases/download/v${version}/ssh-chat-server-x86_64-linux.tar.gz";
          hash = "sha256-jRLe5ucUrjAZoduZEQzJXOaLGU4YwUJZBR+t2pHqslQ=";
        };
        aarch64-linux = {
          url = "https://github.com/Greenstorm5417/sscafs/releases/download/v${version}/ssh-chat-server-aarch64-linux.tar.gz";
          hash = "sha256-opUJPqPTrBmzfahn5HmBKzBVGwr6eTAhL2ET9hlmsi4=";
        };
      };
    in {
      packages = forAllSystems ({ pkgs, system }: {
        default = pkgs.stdenvNoCC.mkDerivation {
          pname = "ssh-chat-server";
          inherit version;
          src = pkgs.fetchurl {
            inherit (release.${system}) url hash;
          };
          sourceRoot = ".";

          # Patch the Ubuntu-built ELF for NixOS (no Rust rebuild).
          nativeBuildInputs = [ pkgs.autoPatchelfHook ];
          buildInputs = [ pkgs.stdenv.cc.cc.lib ];

          installPhase = ''
            runHook preInstall
            mkdir -p $out/bin
            install -Dm755 ssh-chat-server $out/bin/ssh-chat-server
            runHook postInstall
          '';

          meta = {
            description = "sscafs — simple SSH chat and file server";
            mainProgram = "ssh-chat-server";
            platforms = supportedSystems;
            sourceProvenance = [ pkgs.lib.sourceTypes.binaryNativeCode ];
          };
        };
      });

      nixosModules.default = import ./nix/module.nix;
      nixosModules.sshChat = self.nixosModules.default;

      # Dev shell for local source builds only. Deployments must use packages.*.
      devShells = forAllSystems ({ pkgs, ... }: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            rustc
            cargo
            pkg-config
            openssl
            sqlite
          ];
        };
      });
    };
}
