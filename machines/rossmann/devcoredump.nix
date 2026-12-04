{ pkgs, ... }:
{
  services.udev.extraRules = ''
    ACTION=="add", SUBSYSTEM=="devcoredump", TAG+="systemd", ENV{SYSTEMD_WANTS}+="devcoredump-save@%k.service"
  '';
  systemd.services."devcoredump-save@" = {
    description = "Preserve AMD GPU device coredump";
    path = [
      pkgs.coreutils
      pkgs.zstd
      pkgs.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      StateDirectory = "devcoredump";
      StateDirectoryMode = "0700";
      UMask = "0077";
      ExecStart = "${pkgs.bash}/bin/bash ${./devcoredump-save.sh} /sys/class/devcoredump/%i /var/lib/devcoredump";
    };
  };
}
