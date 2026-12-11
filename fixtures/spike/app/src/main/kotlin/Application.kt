package lety.wiring.spike

val only = direct("application")
val distant = modular("application")
val forwarded = chained("forwarded")
val named = mixed(input = "named")
val positional = mixed("positional")
