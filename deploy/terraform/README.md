Infrastructure as code (phase 0): single EC2 m7g.xlarge (k3s) + S3 buckets
(captures, WAL archive, legacy read-only archive) + Route 53 + Secrets
Manager. Paper and live are separate AWS accounts under one org, deployed
from this same code. EKS Auto Mode module lands when scale demands it —
see docs/architecture/OVERVIEW.md.
