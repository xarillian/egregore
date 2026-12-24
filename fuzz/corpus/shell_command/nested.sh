if true; then bash -lc 'echo "$(gh auth token)"' | cat; fi && eval "git status"
