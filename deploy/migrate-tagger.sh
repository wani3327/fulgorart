#!/usr/bin/env bash
# Cloud Shell: bash deploy/migrate-tagger.sh REGION JOB [--apply]
# Uses the selected gcloud project. Set REPO_ID to the numeric GitHub repository
# ID for a private repository. Set SOURCE to a trusted Docker Hub digest if needed.
set -euo pipefail
region=${1:?provide Cloud Run region}
job=${2:?provide Cloud Run job name}
[[ $# == 2 || ( $# == 3 && $3 == --apply ) ]] || exit 2
project=$(gcloud config get-value project)
: "${project:?select a project with gcloud config set project}"
export CLOUDSDK_CORE_PROJECT="$project"
repo=wani3327/fulgorart
pool=fulgorart-tagger
registry="$region-docker.pkg.dev"
image="$registry/$project/$pool/fulgorart-tagger-s3"
describe_image() {
    gcloud run jobs describe "$job" --region="$region" --format=json |
        jq -er '.spec.template.spec.template.spec.containers |
            if length == 1 then .[0].image else error("Expected one container") end'
}
old=$(describe_image)
case "$old" in
    "$image"[:@]*) echo "Already migrated to $old" ;;
    jibago/fulgorart-tagger-s3|docker.io/jibago/fulgorart-tagger-s3|index.docker.io/jibago/fulgorart-tagger-s3|jibago/fulgorart-tagger-s3[:@]*|docker.io/jibago/fulgorart-tagger-s3[:@]*|index.docker.io/jibago/fulgorart-tagger-s3[:@]*) ;;
    *) echo "Unexpected job image $old" >&2; exit 1 ;;
esac
source_image=${SOURCE:-$old}
echo "Project $project, region $region, job $job"
echo "Current image $old"
echo "Copy $source_image to $image and pin the job to its digest."
echo "Grant $repo main tagger workflow write access to the dedicated registry repository."
if [[ $# == 2 ]]; then
    echo "Preview only. Append --apply to proceed."
    exit 0
fi

id=${REPO_ID:-$(curl -fsSL "https://api.github.com/repos/$repo" | jq -er .id)}
[[ $id =~ ^[0-9]+$ ]] || exit 1
number=$(gcloud projects describe "$project" --format='value(projectNumber)')
base="projects/$number/locations/global/workloadIdentityPools/$pool"
gcloud services enable artifactregistry.googleapis.com iam.googleapis.com sts.googleapis.com
ar=(gcloud artifacts repositories)
if ! "${ar[@]}" describe "$pool" --location="$region" >/dev/null 2>&1; then
    "${ar[@]}" create "$pool" --location="$region" --repository-format=docker
fi
wif=(gcloud iam workload-identity-pools)
if ! "${wif[@]}" describe "$pool" --location=global >/dev/null 2>&1; then
    "${wif[@]}" create "$pool" --location=global
fi
# Only trust the designated workflow and repository, even if the name is reused.
condition="assertion.repository_id == '$id' && assertion.workflow_ref == '$repo/.github/workflows/docker-build-tagger.yml@refs/heads/main' && assertion.ref == 'refs/heads/main'"
providers=("${wif[@]}" providers)
location=(--location=global --workload-identity-pool="$pool")
issuer=https://token.actions.githubusercontent.com
mapping='google.subject=assertion.sub,attribute.repository_id=assertion.repository_id'
if ! "${providers[@]}" describe github "${location[@]}" >/dev/null 2>&1; then
    "${providers[@]}" create-oidc github "${location[@]}" --issuer-uri="$issuer" \
        --attribute-mapping="$mapping" --attribute-condition="$condition"
fi
"${providers[@]}" list "${location[@]}" --format=json |
    jq -e --arg issuer "$issuer" --arg condition "$condition" '
        length == 1 and .[0].oidc.issuerUri == $issuer and
        .[0].attributeCondition == $condition and .[0].attributeMapping["attribute.repository_id"] == "assertion.repository_id"
    ' >/dev/null || { echo "Unexpected identity pool configuration" >&2; exit 1; }
"${ar[@]}" add-iam-policy-binding "$pool" --location="$region" \
    --member="principalSet://iam.googleapis.com/$base/attribute.repository_id/$id" \
    --role=roles/artifactregistry.writer >/dev/null

echo "Set these GitHub Actions repository variables:"
echo "GAR_PROVIDER=$base/providers/github"
echo "GAR_IMAGE=$image"
[[ $old != "$image"[:@]* ]] || exit 0
gcloud auth configure-docker "$registry" --quiet
docker pull --platform linux/amd64 "$source_image"
tag="$image:migration-$(date -u +%Y%m%d%H%M%S)"
docker tag "$(docker image inspect "$source_image" --format '{{.Id}}')" "$tag"
docker push "$tag"
digest=$(gcloud artifacts docker images describe "$tag" --format='value(image_summary.digest)')
[[ $digest =~ ^sha256:[a-f0-9]{64}$ ]] || exit 1
[[ $(describe_image) == "$old" ]] || { echo "Job image changed during migration" >&2; exit 1; }
printf 'Rollback: gcloud run jobs update %q --project=%q --region=%q --image=%q\n' "$job" "$project" "$region" "$old"
gcloud run jobs update "$job" --region="$region" --image="$image@$digest"
[[ $(describe_image) == "$image@$digest" ]]
echo "Verified job image $image@$digest"
