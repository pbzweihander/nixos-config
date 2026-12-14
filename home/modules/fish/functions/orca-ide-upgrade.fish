function orca-ide-upgrade --description "Upgrade Orca and refresh its desktop cache"
    command nix run github:pbzweihander/orca-ide-nix#update
    set -l result $status
    echo "Restart both the Orca GUI and daemon to use the installed version."
    return $result
end
