# Running the server on Windows

Not tried: finales-rs was built and run on Linux only. The release
workflow builds `finales.exe`; this is how it would be set up.

```
finales.exe --data-dir C:\ProgramData\finales db init
finales.exe --data-dir C:\ProgramData\finales db add user <name> --usergroup admin
finales.exe --data-dir C:\ProgramData\finales server start --ip 127.0.0.1 --port 13371
```

On its first start the server makes the secret that signs the sign-in
tokens with the system's random generator and keeps it in
`C:\ProgramData\finales\secret.key`. To choose it yourself, write a long
random line (at least 32 characters) into that file beforehand.

The data directory holds the password hashes and `secret.key`, the key
that signs sign-in tokens. Restrict it to the account the server runs
under (and administrators) before the first start; by default
`C:\ProgramData` lets every local user read what is created in it:

```
icacls C:\ProgramData\finales /inheritance:r /grant:r "<service account>:(OI)(CI)F" "Administrators:(OI)(CI)F" "SYSTEM:(OI)(CI)F"
```

Run the server under an account of its own without administrator rights,
not as `SYSTEM`.

`finales.exe` is a console program, not a Windows service. To keep it
running, start it from Task Scheduler ("At startup", "Run whether user is
logged on or not", restart on failure) or wrap it with a service wrapper
such as WinSW or NSSM.

Put a reverse proxy with TLS in front, as on any system.
