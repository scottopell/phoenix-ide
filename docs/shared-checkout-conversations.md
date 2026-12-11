# Working in a checkout you already share

When you create a conversation in a Git directory, Phoenix normally gives it its own worktree so nothing it does touches your checkout. If you work with several agents in one checkout so each sees the others' uncommitted files, choose **Use this checkout** instead.

| Choice | What Phoenix does |
|---|---|
| **Create a managed worktree** (default) | Creates a detached worktree for this conversation. Close removes it. |
| **Use this checkout** | Works in the directory you picked, on its current branch, with its existing changes. Creates no worktree and no branch. |

Phoenix shows the choice only when the directory is a Git checkout.

## What "use this checkout" promises

- The conversation's working directory is the directory you selected (its canonical path), not the repository root. A path that passes through a symbolic link is refused, as for any other new conversation.
- Phoenix does not switch branches, reset, clean, stash, or edit your files, index or Git settings when it creates the conversation, retries or cancels the request, recovers after a restart, or closes the conversation. Close stops the conversation's own processes and moves it to History; the checkout stays as it is.
- Several conversations can use the same checkout at once, and can sit next to managed conversations of the same repository. Each closes independently.

## What it does not do

- It does not coordinate writers. Other tools can edit these same files, and so can this conversation and its Work sub-agents, which also write in the shared directory. Two writers on the same file can overwrite each other.
- It does not protect your work from the agent. The agent can run any command you could, including `git checkout` and `git reset`, so the choice is only as safe as the instructions you give it.
- It needs a Git checkout. For a directory that is not one, Phoenix refuses the request instead of silently creating a worktree or an ordinary conversation.

## Coordinator and saved peers

The Coordinator's `create_conversation` tool takes the same choice as `workspace` (`managed_worktree` or `use_this_checkout`); leave it out for the default. It works the same on a saved peer, where the directory is on the peer's machine. A peer running an older Phoenix rejects the request, and the Coordinator reports that nothing was created. It never falls back to a worktree or to another peer.

## Retrying

The choice is part of the request. Retrying the same request replays it unchanged; changing or dropping the choice is a different request and is refused under the same request id.

## What it looks like

![The workspace choice with "Use this checkout" selected](screenshots/shared-checkout/choice-selected.png)

![A conversation working in the shared directory, showing the checkout's own uncommitted changes](screenshots/shared-checkout/conversation-in-place.png)

![A directory that is not a Git checkout offers no choice](screenshots/shared-checkout/plain-directory-no-choice.png)
