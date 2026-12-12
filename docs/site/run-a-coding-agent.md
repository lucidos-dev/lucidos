# Run a coding agent on your repository

Run Claude Code, Codex, Pi or Copilot on a Git repository you already use. Each coding-agent thread gets its own worktree. You review the diff before deciding what to merge or push.

## Install Lucidos and choose an agent

1. Follow the [Quickstart](quickstart.md) for the macOS desktop app or the macOS and Linux headless installer. There is no Windows build.
2. Open Lucidos. For a default headless install, open <https://localhost:5252> after trusting the local certificate.
3. Choose **+ New workspace** in the workspace picker.
4. Open **Settings → Coding Agents → Binaries** and choose **Install** next to the agent you want. Lucidos checks the download's SHA-256 checksum.
5. Set up access for that agent:

   | Agent | How to connect |
   | --- | --- |
   | Claude Code | Sign in through the Claude Code CLI. |
   | Codex | Sign in through the Codex CLI, or configure its OpenAI API key. |
   | Pi | Configure a provider in **Settings → Providers**, then choose one of its models in Pi's model menu. |
   | Copilot | Sign in under **Settings → Providers → GitHub Copilot**. |

## Register a repository and start a thread

1. Open **Settings → Coding Agents → Repositories → Add Repository**.
2. Fill in **Name** and **Path**, or use **Browse** to find the checkout. Select **Save**.
3. In the compose picker, choose **`<repo>` · repository**. You can also use **＋ Register a repository…** there to add a checkout.
4. Use the agent pill to pick an agent. Describe a change and send the prompt.

When a thread starts on a repository with an `origin`, Lucidos fetches from `origin` in your registered checkout. It tries to fast-forward the default branch. The agent works on its own branch in a separate worktree under the workspace's `.lucidos/worktrees/` directory.

## Answer the agent and review its work

A question card asks for a decision. A permission card asks whether the agent may take a specific action. Review it before choosing **Deny** or **Allow once**. Use **Remember** for options such as **Allow for this thread**, **Always allow** or **Always deny**, when offered.

Open **Diff** in the thread header to review the changes. For your own repository, merge, push or open a pull request using your normal Git workflow. The thread does not have a button that merges or pushes the changes for you.

To try parallel work, start three independent threads. In **Ongoing**, **Blocked** shows threads waiting on you, **Review** shows threads ready to review, and **In flight** shows threads still working. **Kept** lists threads you've pinned.

## What an agent can touch

An agent can usually write inside its own worktree without a card. Git metadata and protected agent configuration can require approval. Claude Code can also write to the workspace `data/` directory and the temporary directory without a card. Commands that the guard classifies as safe and actions covered by existing grants can run without asking again.

To answer questions or permissions away from your desk, [pair your phone](use-it-from-your-phone.md).
