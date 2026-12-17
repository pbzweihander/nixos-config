function agent-wiki-update --description "Install or update agent-wiki in its dedicated Nix profile"
    set -l profiles "$HOME/.local/state/nix/profiles"
    set -l profile "$profiles/agent-wiki"

    if test -e "$profile"
        command nix profile upgrade --profile "$profile" --all
    else
        command mkdir -p "$profiles"; or return $status
        command nix profile add --profile "$profile" 'github:pbzweihander/agent-wiki#default'
    end
end
