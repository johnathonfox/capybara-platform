# Tilt: build a dev image per service and deploy the local overlay.
# Run via `just dev` (bootstraps k3d first) or `tilt up` on an existing cluster.

# Push built images to the k3d local registry (created by deploy/k3d/bootstrap.sh)
# so in-cluster nodes can pull them: host pushes to localhost:5000, pods pull
# from k3d-capybara-registry:5000.
default_registry('localhost:5000', host_from_cluster='k3d-capybara-registry:5000')

# Every service that builds from the shared SERVICE=-arg Dockerfile. A service
# deployed by the manifests but missing here does NOT get skipped — it gets
# deployed with an unbuildable image reference. `default_registry` above only
# rewrites images Tilt builds, so an omitted service keeps the literal name
# `capybara/<svc>:dev`, which resolves to Docker Hub and does not exist. With
# `imagePullPolicy: IfNotPresent` it then runs on whatever stale layer happens
# to be cached on the node and can never be updated — silently, because the pod
# reports 1/1 Running. `strategy-controller` sat in exactly that state from
# 6b57498 until 2026-08-11, which is why the R-BL6a logging fix was committed
# but absent from the cluster. Keep this list in sync with the Deployments in
# deploy/k8s/base/services.yaml (web-ui is the one exception — see below).
services = [
    'feed-handlers', 'consolidator', 'core-api',
    'gateway', 'bot-runtime', 'agent-runner', 'mcp-server',
    'strategy-controller', 'scanner', 'idea-scout', 'index-watch', 'bank-sync',
    'telegram-bot',
]

# The consolidator image also carries the batch tools its CronJobs run
# (deploy/k8s/base/jobs.yaml: gap-stats, F-21; universe-facts, #226; both
# suspended in the local overlay, so they are there for
# `kubectl create job --from=cronjob/<name>`).
tools = {'consolidator': 'gap-stats backfill universe-facts'}
for s in services:
    docker_build('capybara/' + s, '.', dockerfile='Dockerfile',
                 build_args={'SERVICE': s, 'TOOLS': tools.get(s, '')})

# web-ui doesn't fit the shared SERVICE=-arg image: it needs its own
# Dockerfile (dx/wasm/node, no librdkafka bus deps), so it gets its own
# docker_build call outside the loop above.
docker_build('capybara/web-ui', '.', dockerfile='services/web-ui/Dockerfile')

k8s_yaml(kustomize('deploy/k8s/overlays/local'))

# The agent-runner prompts and brief schedule are NOT in the kustomize tree — a
# configMapGenerator may not reference paths outside its own root, and the
# files must stay under services/agent-runner/ as hot-reloadable data. Without
# this resource nothing but a hand-run bootstrap.sh ever refreshes them, which
# is how the cluster came to be running a prompt one commit behind while every
# pod reported healthy (`F-6`, 2026-08-16). `deps` is the whole point: edit a
# prompt and Tilt re-applies it, exactly as editing code rebuilds an image.
local_resource(
    'agent-config',
    cmd='./scripts/sync-agent-configmaps.sh',
    deps=[
        'services/agent-runner/prompts',
        'services/agent-runner/factory_schedule.yaml',
    ],
    labels=['config'],
)

for s in services:
    # agent-runner and bot-runtime are configured below, and Tilt rejects a
    # second k8s_resource call for a name already configured.
    if s in ('agent-runner', 'bot-runtime'):
        continue
    k8s_resource(s)
# bot-runtime's Deployment is scaled to zero on purpose — it exists only to hold
# a Tilt-rewritten image field for strategy-controller to copy (see the comment
# on it in deploy/k8s/base/services.yaml). It must stay in `services` so the
# image keeps being built and pushed, but with no pod to become ready the
# default `pod_readiness='wait'` makes `tilt ci` hang forever: the apply
# succeeds, every other resource goes green, and the run simply never exits.
k8s_resource('bot-runtime', pod_readiness='ignore')
# Started without its prompts, `PromptStore` finds an empty mount (the volume
# is `optional: true`) and every pipeline stage fails with MissingPrompt.
k8s_resource('agent-runner', resource_deps=['agent-config'])
k8s_resource('web-ui', port_forwards=['8081:8080'])
k8s_resource('grafana', port_forwards=['3000:3000'])
