#!/bin/bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
out="$root/target/mobile-kotlin"
: "${KOTLIN_COMPILER_CLASSPATH:?Set the classpath for the Kotlin JVM compiler}"
: "${KOTLIN_LIBRARY_CLASSPATH:?Set the classpath for Kotlin stdlib, coroutines and serialization JSON}"
cargo run --locked -j 5 -p canaveral-sdk-codegen -- --mobile "$out/generated"
java -Xmx1g -XX:ActiveProcessorCount=5 -cp "$KOTLIN_COMPILER_CLASSPATH" \
    org.jetbrains.kotlin.cli.jvm.K2JVMCompiler -no-stdlib -no-reflect \
    -jvm-target 17 -classpath "$KOTLIN_LIBRARY_CLASSPATH" -d "$out/canaveral-sdk.jar" \
    src/sdk/kotlin/src/main/kotlin/org/canaveral/sdk/*.kt "$out/generated/"*.kt
