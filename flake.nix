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

      # Update these on each tagged release (CI updates hashes).
      version = "1.0.0";
      release = {
        x86_64-linux = {
          url = "https://github.com/Greenstorm5417/sscafs/releases/download/v${version}/ssh-chat-server-x86_64-linux.tar.gz";
          # Placeholder until v1.0.0 assets are published; CI release summary prints real SRI hashes.
          hash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        };
        aarch64-linux = {
          url = "https://github.com/Greenstorm5417/sscafs/releases/download/v${version}/ssh-chat-server-aarch64-linux.tar.gz";
          hash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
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
          dontUnpack = false;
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
          };
        };
      });

      nixosModules.default = import ./nix/module.nix;
      nixosModules.sshChat = self.nixosModules.default;

      # Dev shell for contributors who build from source locally.
      # Deployment must use packages.* (precompiled), not this.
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
