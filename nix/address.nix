# <address>:<port>, for a URL or a flag. An IPv6 address goes in brackets.
lib: address: port:
"${if lib.hasInfix ":" address then "[${address}]" else address}:${toString port}"
