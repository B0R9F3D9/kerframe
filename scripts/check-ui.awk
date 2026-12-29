# Keep a short prefix across lines for attributes, imports and split signatures.
function violation(rule) {
    print FILENAME ":" FNR ": UI DAG violation: " rule
    failed = 1
}

FNR == 1 {
    prefix = ""
    outside_app = FILENAME !~ /\/src\/app\//
    update = FILENAME ~ /\/src\/app\/update\//
}

{
    sub(/\/\/.*/, "")
    if (!NF) next
    code = prefix " " $0

    if (code ~ /#[[:space:]]*\[[[:space:]]*path[[:space:]]*=/ ||
        code ~ /#[[:space:]]*\[[[:space:]]*cfg_attr.*,[[:space:]]*path[[:space:]]*=/)
        violation("path attribute in kerframe-ui")
    if (outside_app && code ~ /(^|[^[:alnum:]_])crate[[:space:]]*::[[:space:]]*app([^[:alnum:]_]|$)/)
        violation("crate::app outside app/")
    if (outside_app && code ~ /(^|[^[:alnum:]_])impl[[:space:]]+([^{};]+[[:space:]]+for[[:space:]]+)?App([^[:alnum:]_]|$)/)
        violation("App implementation outside app/")
    if (update && code ~ /(^|[^[:alnum:]_])Element[[:space:]]*</)
        violation("Element belongs in app/view/")

    # Apple awk can split a UTF-8 character when substr truncates by byte.
    prefix = length(code) > 160 ? $0 : code
    sub(/^.*[;{}]/, "", prefix)
}

END { exit failed }
