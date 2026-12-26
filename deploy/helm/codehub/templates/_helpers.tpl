{{/* The name every object of the release starts with. */}}
{{- define "codehub.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}
{{- .Release.Name | trunc 50 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 50 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{/* The labels of every object. */}}
{{- define "codehub.labels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}

{{/* The labels that select the pods of one component (a role, the registry, the runner). Takes "root" and "component". */}}
{{- define "codehub.selector" -}}
app.kubernetes.io/name: {{ .root.Chart.Name }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{/* The server image. */}}
{{- define "codehub.image" -}}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) -}}
{{- end -}}

{{/* A Secret's value as an environment variable. Takes "name", "secret" (a {name, key} value) and "what" for the message. */}}
{{- define "codehub.secretEnv" -}}
- name: {{ .name }}
  valueFrom:
    secretKeyRef:
      name: {{ required (printf "%s names no Secret" .what) .secret.name }}
      key: {{ required (printf "%s names no key" .what) .secret.key }}
{{- end -}}

{{/* A list as YAML, failing where it is empty. Takes "value" and "what" for the message. */}}
{{- define "codehub.nonEmpty" -}}
{{- if empty .value -}}
{{- fail (printf "%s is required" .what) -}}
{{- end -}}
{{- toYaml .value -}}
{{- end -}}

{{/* The pod anti-affinity of a component's replicas. Takes "root", "component" and "mode". */}}
{{- define "codehub.antiAffinity" -}}
{{- if or (eq .mode "soft") (eq .mode "hard") -}}
affinity:
  podAntiAffinity:
{{- if eq .mode "soft" }}
    preferredDuringSchedulingIgnoredDuringExecution:
      - weight: 100
        podAffinityTerm:
          topologyKey: kubernetes.io/hostname
          labelSelector:
            matchLabels:
              {{- include "codehub.selector" . | nindent 14 }}
{{- else }}
    requiredDuringSchedulingIgnoredDuringExecution:
      - topologyKey: kubernetes.io/hostname
        labelSelector:
          matchLabels:
            {{- include "codehub.selector" . | nindent 12 }}
{{- end }}
{{- else if ne .mode "" -}}
{{- fail (printf "%s.antiAffinity is %q, not soft, hard or empty" .component .mode) -}}
{{- end -}}
{{- end -}}

{{/* A HorizontalPodAutoscaler on CPU. Takes "root", "component", "target" (the Deployment's name) and "values". */}}
{{- define "codehub.hpa" -}}
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata:
  name: {{ .target }}
  labels:
    {{- include "codehub.labels" .root | nindent 4 }}
spec:
  scaleTargetRef:
    apiVersion: apps/v1
    kind: Deployment
    name: {{ .target }}
  minReplicas: {{ .values.autoscaling.minReplicas }}
  maxReplicas: {{ .values.autoscaling.maxReplicas }}
  metrics:
    - type: Resource
      resource:
        name: cpu
        target:
          type: Utilization
          averageUtilization: {{ .values.autoscaling.targetCPUUtilizationPercentage }}
{{- end -}}

{{/* A PodDisruptionBudget. Takes "root", "component", "target" and "values". */}}
{{- define "codehub.pdb" -}}
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata:
  name: {{ .target }}
  labels:
    {{- include "codehub.labels" .root | nindent 4 }}
spec:
{{- if not (kindIs "invalid" .values.podDisruptionBudget.minAvailable) }}
  minAvailable: {{ .values.podDisruptionBudget.minAvailable }}
{{- else }}
  maxUnavailable: {{ required (printf "%s.podDisruptionBudget sets neither minAvailable nor maxUnavailable" .component) .values.podDisruptionBudget.maxUnavailable }}
{{- end }}
  selector:
    matchLabels:
      {{- include "codehub.selector" . | nindent 6 }}
{{- end -}}

{{/* "true" where the AuthZEN client signs in OpenBao Transit, after refusing a signer the chart does not know. */}}
{{- define "codehub.authzenTransit" -}}
{{- $signer := .Values.authzen.signer -}}
{{- if not (has $signer (list "file" "transit")) -}}
{{- fail (printf "authzen.signer is file or transit, not %v" $signer) -}}
{{- end -}}
{{- if and (eq $signer "transit") .Values.authzen.keySecret.name -}}
{{- fail "authzen.keySecret goes with authzen.signer=file, not transit" -}}
{{- end -}}
{{- eq $signer "transit" -}}
{{- end }}

{{/*
"true" where check jobs' identity tokens are on, that is where jobToken.issuer is given (ADR 0122),
after refusing the values the server refuses: an audience or a key without an issuer, a signer the
chart does not know, a key beside the Transit signer, and the file signer without its key.
*/}}
{{- define "codehub.jobToken" -}}
{{- $values := .Values.jobToken -}}
{{- if $values.issuer -}}
{{- if not (has $values.signer (list "file" "transit")) -}}
{{- fail (printf "jobToken.signer is file or transit, not %v" $values.signer) -}}
{{- end -}}
{{- if and (eq $values.signer "transit") $values.keySecret.name -}}
{{- fail "jobToken.keySecret goes with jobToken.signer=file, not transit" -}}
{{- end -}}
{{- if and (eq $values.signer "file") (not $values.keySecret.name) -}}
{{- fail "jobToken.keySecret.name is required where jobToken.signer is file" -}}
{{- end -}}
{{- else if or $values.audience $values.keySecret.name -}}
{{- fail "jobToken.audience and jobToken.keySecret go with jobToken.issuer, which is empty" -}}
{{- end -}}
{{- not (empty $values.issuer) -}}
{{- end }}

{{/*
"true" where the role `command` signs in OpenBao Transit, or, where `command` is empty, where any
role does: every role where the AuthZEN client does, and api and runner-api where job identity
tokens are signed there. Takes "root" and "command".
*/}}
{{- define "codehub.transit" -}}
{{- $authzen := eq (include "codehub.authzenTransit" .root) "true" -}}
{{- $job := and (eq (include "codehub.jobToken" .root) "true") (eq .root.Values.jobToken.signer "transit") -}}
{{- $signsJobs := or (eq .command "") (has .command (list "api" "runner-api")) -}}
{{- or $authzen (and $job $signsJobs) -}}
{{- end }}

{{/* "true" where the role `command` mounts the key of job identity tokens: api and runner-api, where the file signer signs them. Takes "root" and "command". */}}
{{- define "codehub.jobTokenKey" -}}
{{- $on := eq (include "codehub.jobToken" .root) "true" -}}
{{- and $on (eq .root.Values.jobToken.signer "file") (has .command (list "api" "runner-api")) -}}
{{- end }}

{{/*
The volumes of a pod's X.509-SVID and its trust domain's bundle (ADR 0093): `spiffe-svid`, holding
`svid.pem` and `key.pem` from `values.svidSecret`, and `spiffe-bundle`, holding `bundle.pem` from
`values.bundleConfigMap`. Mounted whole, not by subPath, so that the files change as the Secret and
the ConfigMap do. `what` names the values in an error.
*/}}
{{- define "codehub.spiffeVolumes" -}}
- name: spiffe-svid
  secret:
    secretName: {{ required (printf "%s.svidSecret.name is required" .what) .values.svidSecret.name }}
    items:
      - key: {{ required (printf "%s.svidSecret names no certificateKey" .what) .values.svidSecret.certificateKey }}
        path: svid.pem
      - key: {{ required (printf "%s.svidSecret names no keyKey" .what) .values.svidSecret.keyKey }}
        path: key.pem
- name: spiffe-bundle
  configMap:
    name: {{ required (printf "%s.bundleConfigMap.name is required" .what) .values.bundleConfigMap.name }}
    items:
      - key: {{ required (printf "%s.bundleConfigMap names no key" .what) .values.bundleConfigMap.key }}
        path: bundle.pem
{{- end }}
