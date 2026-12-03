METRICS_URL ?= http://127.0.0.1:6379/metrics

INSPECTOR = npx @modelcontextprotocol/inspector --cli \
	-e WYRM_METRICS_URL=$(METRICS_URL) cargo run --quiet

.PHONY: tools

tools:
	$(INSPECTOR) --method tools/list
