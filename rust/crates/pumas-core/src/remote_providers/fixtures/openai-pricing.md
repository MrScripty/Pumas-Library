# Pricing

Invented page with the layout of OpenAI's price list. No name or price is real.

<a id="latest-models"></a>

For models with **Long** rates, use **Short** for requests with up to 123,000 input tokens, including cached input.

    Prices per 1M tokens.

Standard

### Standard pricing data

| Model | Short context input | Short context output | Short context cached input | Short context 30m write | Short context 12h write | Long context input | Long context output | Long context cached input | Long context 30m write | Long context 12h write |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| example-base | $3.00 | $12.00 | $0.30 | $3.75 | $7.50 | $6.00 | $18.00 | $0.60 | $7.50 | $15.00 |
| example-noted (<123K context length) | $2.00 | $8.00 | - | - | - | - | - | - | - | - |

| Model | Input | Output | Cached input |
| --- | --- | --- | --- |
| example-mini | $0.50 | $2.00 | $0.05 |

Batch

### Batch pricing data

#### Batch

| Model | Short context input | Short context output | Short context cached input | Short context 30m write | Short context 12h write | Long context input | Long context output | Long context cached input | Long context 30m write | Long context 12h write |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| example-base | $1.50 | $6.00 | $0.15 | $1.875 | $3.75 | $3.00 | $9.00 | $0.30 | $3.75 | $7.50 |

<a id="image-generation"></a>

Standard

### Grouped Pricing Table data

| Model | Modality | Input | Output | Cached input |
| --- | --- | --- | --- | --- |
| example-image | Image | $9.00 | $31.00 | - |
| example-image | Text | $5.50 | - | - |

<a id="other-audio-models"></a>
<a id="transcription-and-speech"></a>

Speech and transcription

### Grouped Pricing Table data

| Model | Use case | Audio input | Text input | Text output | Estimated cost |
| --- | --- | --- | --- | --- | --- |
| example-listen | Transcription | - | - | - | $0.02 / minute |

<a id="specialized-models"></a>

Specialized models

Standard

### Grouped Pricing Table data

| Category | Model | Input | Output | Cached input | 30m write | 12h write |
| --- | --- | --- | --- | --- | --- | --- |
| <a id="research"></a>Research: [Example](https://example.com/research/) | example-research | $4.00 | $16.00 | $0.40 | - | - |
| Search | example-search | $1.00 | $8.00 | $0.10 | - | - |
