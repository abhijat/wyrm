# Wyrm

Dragonfly MCP server

## Requirements

- pip or npm for installing
- Linux x86-64 and glibc 2.28+

## Installation

### Pip

`pip install dragonfly-wyrm`

and to update

`pip install --upgrade dragonfly-wyrm`

### NPM

`npm install -g dragonfly-wyrm`

## Run

Create a `wyrm.toml` with the Dragonfly connection URL and its HTTP metrics endpoint.
Both fields are required.

```toml
dragonfly_url = "redis://127.0.0.1:6379"
metrics_url = "http://127.0.0.1:6379/metrics"
```

Start Wyrm with the config file path.

```sh
wyrm --config-file wyrm.toml
```

From a source checkout, run `make tools` to list MCP tools using `wyrm.toml`.
To use another file, run `make tools CONFIG=/path/to/config.toml`.
