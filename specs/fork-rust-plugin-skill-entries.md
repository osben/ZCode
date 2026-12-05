# zcode-rs: skill roots that are themselves a skill

## Background

A plugin manifest can list single skill directories in `skills`, for example
`"./skills/engineering/tdd"` in the mattpocock-skills plugin. zcode-rs passes each entry to the
skill catalog as a plugin skill root (`PluginSkillRoot`).

Before this change `Reader::load` (`packages/rust-cli/crates/ext/src/skills/load.rs`) treated
every root as a container and only read `<root>/<child>/SKILL.md`. A root that was a skill
directory yielded nothing, or worse, its own subfolders. With mattpocock-skills installed Node
listed 28 plugin skills and zcode-rs listed none of them.

## Rule (Node `scanSkillFilesUnderRoot`, `apps/zcode-cli/packages/adapters/src/skills/scan.ts`)

1. If a skill root contains `SKILL.md` (a regular file), the root itself is one skill. Its
   name is the root's last path segment, prefixed with `<plugin>:` for plugin roots
   (`kit:tdd`).
2. For a plugin root (`SkillSource::Plugin`) scanning stops there: folders inside a single skill
   are not skills (Node `stopAtSkill`).
3. For any other root (managed, user, project, bundled) the scan then goes on to one level of
   child directories as before, so a root with its own `SKILL.md` yields that skill first and
   then its child skills.
4. A root without `SKILL.md` behaves as before: only child directories with `SKILL.md` count.

Size cap, parse cache, display name from frontmatter and dedupe by name are unchanged.

## Acceptance

- A plugin root `/plugins/kit/skills/engineering/tdd` with `SKILL.md` and a nested
  `nested/SKILL.md` yields exactly `kit:tdd`.
- A plugin root `/plugins/kit/skills` whose children are category folders without `SKILL.md`
  yields nothing from them.
- A user root `~/.agents/skills` with its own `SKILL.md` and a child `beta/SKILL.md` yields
  `skills` and `beta`.

Tests: `packages/rust-cli/crates/ext/src/skills/load_tests.rs`
(`a_plugin_root_that_is_itself_a_skill_is_one_skill`,
`a_user_root_with_its_own_skill_file_also_reads_its_children`).
