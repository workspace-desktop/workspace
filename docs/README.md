# Documentation

Start with the [project overview](../README.md). Commands in current documentation
start at the repository root unless a section specifies another directory.

## Using Workspace

- [Installation, nested development, and recovery](../m0/RUNNING-AS-A-SESSION.md)
- [Current feature status and limitations](../m0/STATUS.md)
- [Configuration](../m0/CONFIG.md)
- [Themes](../m0/THEMING.md)
- [DNS resolver](../m0/RESOLVER.md)
- [Application compatibility observations](../m0/APP-COMPATIBILITY.md)
- [Workspace Monitor](../m0/tools/workspace-monitor/README.md)

## Developing Workspace

- [Architecture and repository layout](architecture.md)
- [Development commands and testing](development.md)
- [Contribution workflow](../CONTRIBUTING.md)
- [Publication preparation](publication.md)
- [Implemented Shell Bus API](../shell-bus-api.md)
- [Bar extension API](../m0/the-bar/EXTENSIONS.md)
- [Desktop widgets: the guide for writing one](../m0/the-widgets/WIDGETS.md)
- [Extension registry format](../m0/docs/extension-registry.md)

The root [AGENTS.md](../AGENTS.md) is reserved for maintainer-written agent instructions.
The original M0 agent prompt is historical and must not be used as a current task.

## Historical material

The [archive](archive/README.md) in the Git repository preserves early research,
architecture proposals, build prompts, and UI design notes. Those documents describe
past decisions and tasks; they do not override the current source or references above.
Nightly installation tarballs omit the archive and development screenshots.

Dated audits and plans remain under [m0/docs](../m0/docs/), with historical banners.
Their results apply to the versions and machines described, not to every later commit.
The [monorepo plan](../m0/docs/monorepo-plan.md) proposes a future source layout;
those moves have not happened.
