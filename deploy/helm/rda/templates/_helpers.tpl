{{/* The chart name. */}}
{{- define "rda.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/* The resource name prefix: release-chart, or fullnameOverride. */}}
{{- define "rda.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/* Labels of every resource; pass a dict with "root" and "component". */}}
{{- define "rda.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .root.Chart.Name .root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
app.kubernetes.io/managed-by: {{ .root.Release.Service }}
app.kubernetes.io/version: {{ .root.Chart.AppVersion | quote }}
{{ include "rda.selectorLabels" . }}
{{- end }}

{{/* Selector labels; pass a dict with "root" and "component". */}}
{{- define "rda.selectorLabels" -}}
app.kubernetes.io/name: {{ include "rda.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end }}

{{/* Pods needed for the shards: total / perPod, rounded up. */}}
{{- define "rda.shardPods" -}}
{{- $total := int .Values.shards.total }}
{{- $per := int .Values.shards.perPod }}
{{- if lt $per 1 }}
{{- fail "shards.perPod must be at least 1" }}
{{- end }}
{{- div (add $total (sub $per 1)) $per }}
{{- end }}

{{/*
The image of the bot or the workers, which is your own, so there is no tag
to assume; pass a dict with "name" (its section in the values) and "image".
*/}}
{{- define "rda.botImage" -}}
{{- $tag := required (printf "%s.image.tag must name the tag of your bot's image" .name) .image.tag }}
{{- printf "%s:%s" .image.repository (toString $tag) }}
{{- end }}

{{/* The image of a proxy; pass a dict with "root" and "image". */}}
{{- define "rda.image" -}}
{{- printf "%s:%s" .image.repository (default .root.Chart.AppVersion .image.tag) }}
{{- end }}

{{/* The keys of the Secret a component reads, as JSON; pass a dict with
     "root" and "component". */}}
{{- define "rda.secretKeys" -}}
{{- $secrets := .root.Values.secrets }}
{{- $broker := .root.Values.gatewayProxy.broker }}
{{- $keys := list $secrets.tokenKey }}
{{- $extra := list }}
{{- if eq .component "bot" }}
{{- $extra = $secrets.extraKeys.bot }}
{{- else if eq .component "worker" }}
{{- $extra = $secrets.extraKeys.workers }}
{{- else if eq .component "gateway" }}
{{- $extra = $secrets.extraKeys.gatewayProxy }}
{{- else }}
{{- $extra = $secrets.extraKeys.restProxy }}
{{- end }}
{{- if or (eq .component "rest") (and .root.Values.restProxy.enabled (ne .component "gateway")) }}
{{- $keys = append $keys $secrets.proxySecretKey }}
{{- end }}
{{- if or (eq .component "gateway") (and .root.Values.gatewayProxy.enabled (eq .component "worker")) }}
{{- $keys = append $keys $secrets.snapshotSecretKey }}
{{- end }}
{{- if or (eq .component "gateway") (eq .component "worker") }}
{{- if .root.Values.gatewayProxy.signEnvelopes }}
{{- $keys = append $keys $secrets.macKeyKey }}
{{- end }}
{{- if and (ne $broker.kind "redis") $broker.urlFromSecret }}
{{- $keys = append $keys $secrets.brokerUrlKey }}
{{- end }}
{{- end }}
{{- if .root.Values.redis.urlFromSecret }}
{{- $keys = append $keys $secrets.redisUrlKey }}
{{- end }}
{{- concat $keys (default (list) $extra) | uniq | toJson }}
{{- end }}

{{/* The Secret volume of a pod, with only the files its component reads;
     pass a dict with "root" and "component". */}}
{{- define "rda.secretVolume" -}}
- name: secrets
  secret:
    secretName: {{ required "secrets.name must name an existing Secret" .root.Values.secrets.name }}
    defaultMode: 0440
    items:
      {{- range fromJsonArray (include "rda.secretKeys" .) }}
      - key: {{ . | quote }}
        path: {{ . | quote }}
      {{- end }}
{{- end }}

{{/* The Secret volume mount every container uses. */}}
{{- define "rda.secretMount" -}}
- name: secrets
  mountPath: {{ .Values.secrets.mountPath }}
  readOnly: true
{{- end }}

{{/* The path of a key of the Secret; pass a dict with "root" and "key". */}}
{{- define "rda.secretPath" -}}
{{- printf "%s/%s" .root.Values.secrets.mountPath .key }}
{{- end }}

{{/* The pod index of a StatefulSet pod, from its label. */}}
{{- define "rda.podIndex" -}}
valueFrom:
  fieldRef:
    fieldPath: metadata.labels['apps.kubernetes.io/pod-index']
{{- end }}

{{/* The bot's Redis settings (BOT_REDIS_*), when Redis is configured. */}}
{{- define "rda.botRedisEnv" -}}
{{- if .Values.redis.urlFromSecret }}
- name: BOT_REDIS_URL_FILE
  value: {{ include "rda.secretPath" (dict "root" . "key" .Values.secrets.redisUrlKey) | quote }}
{{- else if .Values.redis.url }}
- name: BOT_REDIS_URL
  value: {{ .Values.redis.url | quote }}
{{- end }}
{{- if or .Values.redis.urlFromSecret .Values.redis.url }}
- name: BOT_REDIS_PREFIX
  value: {{ .Values.redis.prefix | quote }}
{{- end }}
{{- end }}

{{/* The proxy's Redis settings (RDA_PROXY_REDIS_*), when configured. */}}
{{- define "rda.proxyRedisEnv" -}}
{{- if .Values.redis.urlFromSecret }}
- name: RDA_PROXY_REDIS_URL_FILE
  value: {{ include "rda.secretPath" (dict "root" . "key" .Values.secrets.redisUrlKey) | quote }}
{{- else if .Values.redis.url }}
- name: RDA_PROXY_REDIS_URL
  value: {{ .Values.redis.url | quote }}
{{- end }}
{{- end }}

{{/* The REST proxy settings of bot and worker pods. */}}
{{- define "rda.restProxyEnv" -}}
{{- if .Values.restProxy.enabled }}
- name: BOT_REST_PROXY_URL
  value: {{ printf "http://%s-rest:%d" (include "rda.fullname" .) (int .Values.restProxy.port) | quote }}
- name: BOT_REST_PROXY_SECRET_FILE
  value: {{ include "rda.secretPath" (dict "root" . "key" .Values.secrets.proxySecretKey) | quote }}
{{- end }}
{{- end }}

{{/* The snapshot URLs of every gateway proxy, comma-separated. */}}
{{- define "rda.snapshotUrls" -}}
{{- $fullname := include "rda.fullname" . }}
{{- $replicas := int .Values.gatewayProxy.replicas }}
{{- if lt $replicas 1 }}
{{- $replicas = int (include "rda.shardPods" .) }}
{{- end }}
{{- $urls := list }}
{{- range $index := until $replicas }}
{{- $urls = append $urls (printf "http://%s-gateway-%d.%s-gateway.%s.svc:%d" $fullname $index $fullname $.Release.Namespace (int $.Values.gatewayProxy.metricsPort)) }}
{{- end }}
{{- join "," $urls }}
{{- end }}

{{/* Probes on a health port; pass a dict with "port", "startup",
     "liveness" and "readiness" (each a map with periodSeconds and
     failureThreshold, or nil). */}}
{{- define "rda.probes" -}}
{{- with .startup }}
startupProbe:
  httpGet:
    path: /healthz
    port: {{ $.port }}
  periodSeconds: {{ .periodSeconds }}
  failureThreshold: {{ .failureThreshold }}
{{- end }}
livenessProbe:
  httpGet:
    path: /healthz
    port: {{ .port }}
  periodSeconds: {{ dig "periodSeconds" 10 (default (dict) .liveness) }}
  failureThreshold: {{ dig "failureThreshold" 6 (default (dict) .liveness) }}
readinessProbe:
  httpGet:
    path: /readyz
    port: {{ .port }}
  periodSeconds: {{ dig "periodSeconds" 5 (default (dict) .readiness) }}
  failureThreshold: {{ dig "failureThreshold" 3 (default (dict) .readiness) }}
{{- end }}

{{/* Pod security settings: the distroless `nonroot` user, and the
     Secret's files readable by its group. */}}
{{- define "rda.podSecurity" -}}
securityContext:
  runAsNonRoot: true
  runAsUser: 65532
  runAsGroup: 65532
  fsGroup: 65532
  seccompProfile:
    type: RuntimeDefault
{{- end }}

{{/* Restricted container security settings. */}}
{{- define "rda.containerSecurity" -}}
securityContext:
  runAsNonRoot: true
  allowPrivilegeEscalation: false
  readOnlyRootFilesystem: true
  capabilities:
    drop: ["ALL"]
{{- end }}
