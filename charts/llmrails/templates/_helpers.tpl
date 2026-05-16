{{/*
Expand the name of the chart.
*/}}
{{- define "llmrails.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
*/}}
{{- define "llmrails.fullname" -}}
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

{{/*
Chart label for the helm.sh/chart annotation.
*/}}
{{- define "llmrails.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels for every generated resource.
*/}}
{{- define "llmrails.labels" -}}
helm.sh/chart: {{ include "llmrails.chart" . }}
{{ include "llmrails.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- with .Values.commonLabels }}
{{ toYaml . }}
{{- end }}
{{- end }}

{{/*
Pod selector labels.
*/}}
{{- define "llmrails.selectorLabels" -}}
app.kubernetes.io/name: {{ include "llmrails.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
Service account name. When `create` is false, fall back to `default`.
*/}}
{{- define "llmrails.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "llmrails.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Image reference. Defaults image.tag to .Chart.AppVersion when empty.
*/}}
{{- define "llmrails.image" -}}
{{- $repo := .Values.image.repository -}}
{{- $tag := default .Chart.AppVersion .Values.image.tag -}}
{{- printf "%s:%s" $repo $tag -}}
{{- end }}

{{/*
Name of the Secret carrying the static admin key. Uses
`existingAdminKeySecret` when set; otherwise the chart-created
`<release>-admin`.
*/}}
{{- define "llmrails.adminKeySecretName" -}}
{{- if .Values.secrets.existingAdminKeySecret -}}
{{- .Values.secrets.existingAdminKeySecret -}}
{{- else -}}
{{- printf "%s-admin" (include "llmrails.fullname" .) -}}
{{- end -}}
{{- end }}
