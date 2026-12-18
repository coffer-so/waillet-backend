# Waillet inference budget

[Production](README.md) uses the Venice API. OpenRouter is available as a manual alternative. Its default model, `deepseek-v4-1-flash-1214`, costs **$11.16 per 31 days** at the baseline below. The older `deepseek-v4-flash` costs $9.41. The model passed a live API check. Compare wallet-specific quality on a representative evaluation set before switching.

## Venice API

[USD rates](https://docs.venice.ai/pricing) checked against the [text catalog](https://api.venice.ai/api/v1/models?type=text) on 2026-12-18. Monthly estimates cover **30 / 31 days** at 100 users × 2 calls daily (6,000 / 6,200 calls). Each call costs `(input × input rate + output × output rate) / 1,000,000` USD.

| Model ID | $ per 1M in / out | 10k in + 500 out | 20k in + 500 out | 10k in + 2k out |
| --- | ---: | ---: | ---: | ---: |
| `deepseek-v4-1-flash-1214` | 0.15 / 0.60 | $10.80 / $11.16 | $19.80 / $20.46 | $16.20 / $16.74 |
| `deepseek-v4-flash` | 0.138 / 0.275 | $9.11 / $9.41 | $17.39 / $17.96 | $11.58 / $11.97 |
| `grok-4-3` via Venice | 1.42 / 2.83 | $93.69 / $96.81 | $178.89 / $184.85 | $119.16 / $123.13 |
| `qwen-4-35b-a3b` (beta) | 0.04 / 0.30 | $3.30 / $3.41 | $5.70 / $5.89 | $6.00 / $6.20 |

Input includes system instructions, history, wallet data and the question. The [Venice adapter](../server/src/model.rs) requests at most 500 output tokens. The 2k column is hypothetical. The backend now caps the complete serialized request at 16,384 UTF-8 bytes. The input columns are pricing scenarios independent of that ceiling. One wallet can start at most two chat turns per rolling minute. Estimates use uncached text rates and exclude retries, paid tools, taxes and subscription fees. Qwen has the lowest baseline price but beta availability can change.

- On the 1214 model, $50 covers about 51,763 input tokens per call with 500 output over 31 days, before local limits. Set a [dedicated Venice Inference key](https://docs.venice.ai/guides/getting-started/managing-api-keys) to `consumptionLimit.usd=40` and `limitPeriod=MONTH` for a margin. DIEM has a separate cap.
- Set `WAILLET_DAILY_TOKEN_LIMIT=5000000` for Venice. The default 1M falls short of 2.1M measured tokens/day at baseline or 4.1M at 20k input. The [local meter](../server/src/usage.rs) reserves serialized request bytes plus 2,048, then replaces each hold with measured usage. Missing measurements keep the hold until UTC midnight. Usage can exceed estimates, so this cannot enforce a dollar ceiling.
