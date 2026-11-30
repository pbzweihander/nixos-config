{
  pkgs,
  inputs,
  config,
  lib,
  ...
}:
with inputs;
{
  disabledModules = [
    "services/networking/netbird.nix"
  ];

  imports = [
    ../modules/boot.nix
    ../modules/networking.nix

    srvos.nixosModules.common
    srvos.nixosModules.mixins-nix-experimental
    home-manager.nixosModules.home-manager
    nix-index-database.nixosModules.nix-index
    multiverse.nixosModules.default

    ../modules/users.nix
  ];

  system.stateVersion = "26.05";

  nixpkgs = {
    overlays = [ (import ../overlays { inherit inputs lib; }) ];
    config.allowUnfree = true;
  };
  nix = {
    settings = {
      trusted-users = [
        "root"
        "@wheel"
      ];
      extra-experimental-features = [
        "nix-command"
        "flakes"
      ];
      extra-substituters = [ "https://nix-community.cachix.org" ];
      extra-trusted-public-keys = [
        "nix-community.cachix.org-1:mB9FSh9qf2dCimDSUo8Zy7bkq5CX+/rkCWyvRCYg3Fs="
      ];
    };
  };

  services = {
    fstrim.enable = true;
    fwupd.enable = true;
    logrotate.checkConfig = false;
    lorri.enable = true;
  };

  home-manager = {
    useGlobalPkgs = true;
    useUserPackages = true;
    backupFileExtension = "home-manager-backup";
    extraSpecialArgs = {
      inherit inputs;
      inherit (config) multiverse;
    };
  };

  programs = {
    appimage = {
      enable = true;
      binfmt = true;
    };
    nh = {
      enable = true;
      flake = "/home/pbzweihander/nixos-config";
      clean = {
        enable = true;
        extraArgs = "--keep-since 7d --keep 3";
      };
    };
    command-not-found.enable = false;
    nix-index-database.comma.enable = true;
    nix-index.enableFishIntegration = false;
  };

  environment.systemPackages = with pkgs; [
    bubblewrap
    direnv
    doggo
    eva
    fd
    file
    fzf
    helix
    jq
    lsd
    nil
    nixfmt
    nix-tree
    pciutils
    pwgen
    python3
    ripgrep
    statix
    unrar
    unzip
    usbutils
    uv
    vim
    wget
    xh
    yq-go
    zip
  ];

  multiverse = {
    enable = true;
    config.allowUnfree = true;
    pins = {
      netbird = "0.83.2";
      netbird-ui = "0.83.2";
    };
  };
}
