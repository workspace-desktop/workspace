# Workspace implementation

This directory contains the current desktop implementation. Its name comes from
the first milestone; the compositor and shell components are already implemented.

- [Project overview](../README.md)
- [Architecture and component map](../docs/architecture.md)
- [Build, test, and debugging commands](../docs/development.md)
- [Running and installing](RUNNING-AS-A-SESSION.md)
- [Configuration](CONFIG.md)
- [Current feature status](STATUS.md)

From the repository root, after installing dependencies, run nested with:

```sh
WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh
```
