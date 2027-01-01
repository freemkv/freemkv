#!/usr/bin/env bash
# aws-here.sh: brings the AWS command line tool to a Linux machine that has none, as our own do. Elsewhere it does nothing.
set -euo pipefail
command -v aws >/dev/null && exit 0
version=2.44.8
case "$(uname -m)" in
  aarch64) sum=6310548fa94e90bfa2a789495d841076a5997ae484ede67dca89c7e649a8e348 ;;
  x86_64) sum=26bcf80dd4a42ea441b4d0e6a993bc517814e4aa2af56d9b943996148cbeae32 ;;
esac
cd "$RUNNER_TEMP"
curl -fsSL --retry 3 -o aws.zip "https://awscli.amazonaws.com/awscli-exe-linux-$(uname -m)-$version.zip"
echo "$sum  aws.zip" | sha256sum -c -
unzip -q aws.zip
./aws/install -i "$RUNNER_TEMP/aws-cli" -b "$RUNNER_TEMP/aws-bin"
"$RUNNER_TEMP/aws-bin/aws" --version
echo "$RUNNER_TEMP/aws-bin" >> "$GITHUB_PATH"
