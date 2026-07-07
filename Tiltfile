# Tilt: build a dev image per service and deploy the local overlay.
# Run via `just dev` (bootstraps k3d first) or `tilt up` on an existing cluster.
services = [
    'feed-handlers', 'consolidator', 'core-api',
    'gateway', 'bot-runtime', 'agent-runner',
]

for s in services:
    docker_build('capybara/' + s, '.', dockerfile='Dockerfile', build_args={'SERVICE': s})

k8s_yaml(kustomize('deploy/k8s/overlays/local'))

for s in services:
    k8s_resource(s)
k8s_resource('grafana', port_forwards=['3000:3000'])
