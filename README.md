# sscafs

**s**imple **s**sh **c**hat **a**nd **f**ile **s**erver — a lightweight, self-hosted Rust service combining persistent group chat and private file sharing over SSH.

```bash
ssh chat.green-storm.site          # chat TUI
sftp files@chat.green-storm.site   # shared files
```

Both interfaces share one SSH listener, one hard-coded public-key allowlist, and identity derived from the authenticated key (not the SSH username). The username only selects the interface: anything except `files` opens chat; `files` opens SFTP.

## Features

- SSH public-key authentication only (no passwords, guests, or registration)
- Full-screen chat TUI (ratatui) with history, search, typing indicators, presence
- SFTP virtual filesystem at `/shared` with race-safe uploads
- SQLite persistence via SQLx (WAL, FTS5 search)
- Precompiled Nix flake packages (no Rust compilation on the VPS)

## Build from source

```bash
cargo build --release
```

Binary: `target/release/ssh-chat-server`

## Local quick start

```bash
mkdir -p /tmp/sscafs/{files,uploads-tmp}
ssh-keygen -t ed25519 -f /tmp/sscafs/ssh_host_ed25519_key -N ""
# Copy config/example.toml, point paths at /tmp/sscafs, add your public key
./target/release/ssh-chat-server --config /path/to/sscafs.toml
ssh -p 2222 localhost
sftp -P 2222 files@localhost
```

## Configuration

See [`config/example.toml`](config/example.toml). Startup refuses duplicate usernames/keys, malformed keys, missing host keys, and unsafe storage paths.

## NixOS

The flake installs a **precompiled** release binary. It does **not** compile Rust during `nixos-rebuild`.

```nix
{
  inputs.sscafs.url = "github:Greenstorm5417/sscafs";

  outputs = { nixpkgs, sscafs, ... }: {
    nixosConfigurations.vps = nixpkgs.lib.nixosSystem {
      modules = [
        sscafs.nixosModules.default
        {
          services.sshChat = {
            enable = true;
            package = sscafs.packages.x86_64-linux.default;
            port = 2222;
            dataDir = "/var/lib/ssh-chat";
            configFile = ./ssh-chat.toml;
            openFirewall = true;
          };
        }
      ];
    };
  };
}
```

Generate a host key once:

```bash
sudo -u ssh-chat ssh-keygen -t ed25519 -f /var/lib/ssh-chat/ssh_host_ed25519_key -N ""
```

After publishing a release, update `flake.nix` `release.*.hash` values (CI prints SRI hashes).

Current packaged version: **v1.0.0** (precompiled binary only — no Rust compile on the VPS).

## Chat keys

| Key | Action |
|-----|--------|
| Enter | Send |
| Ctrl+F | Search |
| Ctrl+O | Message / file detail |
| Tab | Help |
| PageUp / Up | Scroll back |
| Ctrl+C | Disconnect |

## License

MIT
