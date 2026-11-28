# Tutorial 4: A process with people and instruments

You will run one of the example processes from start to end and follow it
on its diagram. The process is an order for an electrolyte: a researcher
orders, purchasing approves larger orders, a robot mixes, lab staff
deliver, the researcher confirms.

## Before you start

The demo must be running. You need three people: `ada` (researcher),
`omar` (purchasing) and `lena` (lab staff). Use separate private windows,
or sign out and in again.

## 1. Start the process

As `ada`, open **Processes** and click **Electrolyte order**. The diagram
shows the steps. Under *Start instance*:

| Field | Enter |
|---|---|
| Salt fraction | `0.1` |
| EC share of the solvent | `0.3` |
| Volume | `20` |
| Deliver to | Assembly lab |
| What is it for? | `Tutorial` |
| Reference | `My order` |

Press **Start**. You are on the page of the instance. On the diagram, the
step *Approve the order* is marked as waiting for a person: the order is
above 10 ml, so the process took the path through purchasing.

## 2. Approve

As `omar`, open **Tasks** and select **Approve the order** (the one for
*My order*). The task shows what was ordered. Choose **Approve** and press
**Complete task**.

On `ada`'s instance page the diagram moves on: *Mix the electrolyte* is
waiting for a result. This step is a request for the capability
`electrolyte / flow`. A simulated robot serves it within a few seconds.

## 3. Deliver

The next step, *Bring it to the requester*, is a request for
`transport / transport_service`. That capability is served by another
process, *Sample transport*, which gives a task to lab staff.

As `lena`, open **Tasks**. There are several tasks called **Carry the
sample**; select the newest. Its header says which order it belongs to
(*a request from Electrolyte order (My order)*). Tick **The sample is at
its destination**, enter your name under *Carried by*, and press
**Complete task**.

## 4. Confirm

As `ada`, open **Tasks**, select **Confirm receipt**, tick **I have
received it** and press **Complete task**.

Open **Processes**, **Electrolyte order** again: under *Instances*, *My
order* is `completed`.

## 5. Look at what happened

Open the instance.

* The diagram shows the path that was taken.
* The **Timeline** slider under it rewinds the diagram through the run.
* *History* lists every step with who did it and when.
* *Requests* lists the two requests the process posted.
* **Download record** gives the whole run as one file, and **Replay** runs
  it again from that file without asking anybody.

## What you have seen

* A process step can be a task for a person or a request for a capability.
* A request can itself be served by a process, so one lab's process can
  be a step in another's.
* Every run is recorded and can be replayed.

To change the process, press **Edit model** on its page. The modeler, the
record and the replay are described in
[Records and replay](../records-and-replay.md).
