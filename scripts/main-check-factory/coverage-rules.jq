def strings_array: type == "array" and all(.[]; type == "string");

def valid_conditions:
    . == null or . == {} or (
        type == "object" and keys == ["ref_name"] and (.ref_name |
            type == "object" and keys == ["exclude", "include"] and
            (.include | strings_array) and (.exclude | strings_array))
    );

# A glob cannot match beyond a conflicting literal prefix.
# Special selectors and unfamiliar syntax never prove disjointness.
def disjoint_include($namespace):
    . as $pattern |
    match("^[^*?\\[\\\\]*").string as $literal |
    startswith("refs/") and (
        if $literal == $pattern then startswith($namespace) | not
        else ($literal | startswith($namespace) | not) and ($namespace | startswith($literal) | not)
        end
    );

def excludes_namespace($namespace):
    .ref_name != null and (.ref_name |
        (.exclude | index("~ALL")) != null or
        ((.include | length) > 0 and all(.include[]; disjoint_include($namespace)))
    );

length == 1 and (.[0] |
    .id == $id and .target == $target and .enforcement == "active" and
    (.conditions | valid_conditions) and (.rules | type == "array" and all(.[]; .type | type == "string")) and (
        all(.rules[]; .type == "deletion") or
        ($target == "branch" and (.conditions | excludes_namespace($namespace)))
    )
)
