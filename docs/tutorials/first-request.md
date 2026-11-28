# Tutorial 1: Your first request

You will post a request as a researcher, answer it as lab staff, and see
the result arrive. It takes about five minutes and needs nothing but the
demo.

## Before you start

Start the demo and note the password it prints:

```
cargo run --release -p finales-cli -- demo
```

Open http://127.0.0.1:13371 in two browser windows (one of them private,
so that two people can be signed in at once). Sign in as `ada` in the
first and as `lena` in the second.

## 1. Post a request

As `ada`:

1. Open **Requests** and press **New request**.
2. Under *Capability*, select `inspection / visual`. The form below it
   now shows the two parameters this capability takes.
3. Fill in *Items* (for example `Vials of batch 12`) and *Look for*
   (`Cracks, cloudy liquid`).
4. Press **Post request**.

You are now on the page of the request. Its status is `pending`: no tenant
has taken it yet. Keep this page open.

What happened: `ada` belongs to the tenant *Research group*, and the
request was posted in its name. The capability `inspection / visual` is
offered by the tenant *Lab hands*, whose requests are answered by people.

## 2. Answer it

As `lena`, who is a member of *Lab hands*:

1. Open **Tasks**. The request is in the list as `inspection / visual`,
   marked `open`.
2. Select it. You see the instructions of the lab, the parameters `ada`
   entered, and a form for the result.
3. Press **Claim**. The request is now reserved for *Lab hands*, and your
   colleagues see that you have it.
4. Fill in *What you saw* and *Inspected by*, then press **Post result**.

## 3. See the result

Back in `ada`'s window the page has updated by itself: the status is
`resolved` and the result is shown under *Result*.

## What you have seen

* A **capability** says what can be asked for and what comes back.
* A **request** is posted in the name of a tenant and waits as `pending`
  until a tenant that offers the capability takes it (`reserved`) and
  posts a **result** (`resolved`).
* The interface learns of changes from the server; nobody had to reload.

Next: [answer requests with a program](first-tenant.md), or see how
[a lab is set up](lab-with-people.md).
