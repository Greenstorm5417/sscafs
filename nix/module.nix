{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.sshChat;
in
{
  options.services.sshChat = {
    enable = lib.mkEnableOption "sscafs private SSH chat and file server";

    package = lib.mkOption {
      type = lib.types.package;
      description = "sscafs package (precompiled release binary).";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 2222;
      description = "TCP port the service listens on (configured in configFile).";
    };

    dataDir = lib.mkOption {
      type = lib.types.path;
      default = "/var/lib/ssh-chat";
      description = "State directory for database, files, and host key.";
    };

    configFile = lib.mkOption {
      type = lib.types.path;
      description = "Path to the sscafs TOML configuration file.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the configured port in the firewall.";
    };
  };

  config = lib.mkIf cfg.enable {
    users.users.ssh-chat = {
      isSystemUser = true;
      group = "ssh-chat";
      home = cfg.dataDir;
      createHome = true;
      description = "sscafs SSH chat service user";
    };
    users.groups.ssh-chat = { };

    systemd.tmpfiles.rules = [
      "d ${cfg.dataDir} 0700 ssh-chat ssh-chat -"
      "d ${cfg.dataDir}/files 0700 ssh-chat ssh-chat -"
      "d ${cfg.dataDir}/uploads-tmp 0700 ssh-chat ssh-chat -"
    ];

    networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];

    systemd.services.ssh-chat = {
      description = "sscafs — Private SSH Chat and File Server";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      serviceConfig = {
        User = "ssh-chat";
        Group = "ssh-chat";
        ExecStart = "${cfg.package}/bin/ssh-chat-server --config ${cfg.configFile}";
        Restart = "on-failure";
        RestartSec = 5;
        WorkingDirectory = cfg.dataDir;
        StateDirectory = "ssh-chat";
        StateDirectoryMode = "0700";
        NoNewPrivileges = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectControlGroups = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        RestrictAddressFamilies = [
          "AF_UNIX"
          "AF_INET"
          "AF_INET6"
        ];
        ReadWritePaths = [ cfg.dataDir ];
      };
    };
  };
}
