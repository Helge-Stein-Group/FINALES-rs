# Python client

`clients/python/finales_client.py` is one file without dependencies. Copy
it next to a script and import it. It works against FINALES2 and against
finales-rs; what only finales-rs has is marked.

```{eval-rst}
.. automodule:: finales_client
   :no-members:

.. autoclass:: finales_client.Client
   :members:

.. autoclass:: finales_client.Tenant
   :members:

.. autoclass:: finales_client.Quote
   :members:

.. autoclass:: finales_client.RemoteFile

.. autoexception:: finales_client.FinalesError
```
