use anyhow::{Context, bail, ensure};
use prometheus_parse::{Sample, Scrape, Value};
use std::collections::HashMap;
use std::time::Duration;

pub(crate) struct MetricsCollector {
    client: reqwest::Client,
    url: reqwest::Url,
}

impl MetricsCollector {
    pub(crate) fn new(url: &str) -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()?,
            url: url.parse()?,
        })
    }

    pub(crate) async fn fetch(&self) -> anyhow::Result<String> {
        let response = self
            .client
            .get(self.url.clone())
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(response)
    }

    pub(crate) async fn collect_connection_memory_bytes(&self) -> anyhow::Result<Option<u64>> {
        let text = self.fetch().await?;
        parse_connection_memory_bytes(&text)
    }
}

pub(crate) fn samples(input: &str) -> anyhow::Result<Vec<Sample>> {
    let lines = input.lines().map(|line| Ok(line.to_owned()));
    let scrape = Scrape::parse(lines)?;
    Ok(scrape.samples)
}

fn validate_float_gauge(value: &Value) -> anyhow::Result<f64> {
    let value = match value {
        Value::Gauge(value) => *value,
        _ => bail!("value is not a Gauge"),
    };
    ensure!(
        value.is_finite()
            && value >= 0.0
            && value.fract() == 0.0
            && value < 18_446_744_073_709_551_616.0,
        "value must be a finite unsigned integer, got {value}"
    );
    Ok(value)
}

pub(crate) fn memory_by_class(samples: &[Sample]) -> anyhow::Result<HashMap<String, u64>> {
    let mem_samples = samples
        .iter()
        .filter(|s| s.metric == "dragonfly_memory_by_class_bytes");
    let mut result: HashMap<_, _> = Default::default();
    for ms in mem_samples {
        let class = ms
            .labels
            .get("class")
            .context("memory_by_class_bytes sample has no class label")?;
        let value = validate_float_gauge(&ms.value)?;
        result.insert(class.to_owned(), value as u64);
    }
    ensure!(!result.is_empty(), "empty dragonfly_memory_by_class_bytes");
    Ok(result)
}

pub(crate) fn parse_connection_memory_bytes(input: &str) -> anyhow::Result<Option<u64>> {
    let lines = input.lines().map(|line| Ok(line.to_owned()));
    let scrape = Scrape::parse(lines)?;
    let mut result = None;
    for sample in scrape.samples {
        if sample.metric != "dragonfly_connection_memory_bytes" {
            continue;
        }
        let value = validate_float_gauge(&sample.value)?;
        result = Some(value as u64);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mem_bytes() {
        let input = r#"
# TYPE unrelated_metric gauge
unrelated_metric 123
# TYPE dragonfly_memory_by_class_bytes gauge
dragonfly_memory_by_class_bytes{class="table_used"} 4096
dragonfly_memory_by_class_bytes{class="pipeline_queue"} 0
dragonfly_memory_by_class_bytes{class="object_used"} 8192
        "#;
        let samples = samples(input).unwrap();
        let result = memory_by_class(&samples).unwrap();
        assert_eq!(
            result,
            HashMap::from([
                ("table_used".to_owned(), 4096),
                ("object_used".to_owned(), 8192),
                ("pipeline_queue".to_owned(), 0),
            ])
        );
    }
}
