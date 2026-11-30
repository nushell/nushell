export complete [kubectl get] [
  kind: text
  name: lookup kube.resources [kind: kind namespace: --namespace context: --context]
  --namespace(-n): text
  --context: text
]
export complete [kubectl delete] [
  type: text
  object: lookup kube.resources [kind: type context: --context namespace: --namespace]
  --namespace(-n): text
  --context: text
]
export complete [kubectl describe] [
  resource-kind: text
  selected: lookup kube.resources [context: --context namespace: --namespace kind: resource-kind]
  --namespace(-n): text
  --context: text
]
