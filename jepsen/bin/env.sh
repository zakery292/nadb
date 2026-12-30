# sourced by the other scripts
JN=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
export LEIN_HOME=$JN/lein JAVA_HOME=$JN/jdk PATH=$JN/jdk/bin:$PATH
