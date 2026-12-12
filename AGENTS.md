# fulgorart

Claude Code previously worked on this project. Multiple agents may share this checkout. Check `git status` before editing and before committing. Preserve other agents’ work and stage only your own changes.

## Shared project memory

Keep project memories, context, and handoff notes in [`.agents/`](.agents/) at the repository root. Do not use `~/.codex` for project memory. Read the relevant notes before working and update this index whenever you add, rename, or remove a note.

The original Claude Code files were copied from Windows Downloads. They contain personal and infrastructure details, so they stay local to this checkout. Verify dated operational notes before relying on them.

- [Commit preferences](.agents/commit-every-job.md) — Commit each completed, checked job on main with a short lowercase subject. Ask before pushing, building or publishing Docker images, deploying, or accessing hoshiyomi.
- [Demo deployment](.agents/hoshiyomi-deploy.md) — Hoshiyomi hosting, Docker Compose, storage, and GitHub Actions builds.
- [Pixiv import pipeline](.agents/gallery-dl-pipeline.md) — Bookmark downloads, metadata format, CLI import, tagging, and known script issues.
- [Original Claude Code index](.agents/MEMORY.md) — Historical list of the imported notes. Maintain the current index here in AGENTS.md.
