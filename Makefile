CONFIG ?= wyrm.toml

.PHONY: tools

tools:
	npx @modelcontextprotocol/inspector --cli --method tools/list -- cargo run --quiet -- --config-file "$(CONFIG)"
