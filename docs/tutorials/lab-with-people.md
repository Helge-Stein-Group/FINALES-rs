# Tutorial 3: A lab that people answer

You will set up a lab whose requests are answered by a person with a
form, without writing a program. Everything is done in the interface.

## Before you start

The demo must be running. Sign in as `admin` in one window and as `lena`
in a second (private) window.

## 1. Register the capability

As `admin`, open **Capabilities**, press **Register capability** and paste:

```json
{
  "quantity": "ph",
  "method": "glass_electrode",
  "json_schema_specifications": {
    "type": "object",
    "properties": {"sample": {"type": "string", "description": "The label on the bottle."}},
    "required": ["sample"]
  },
  "json_schema_result_output": {
    "type": "object",
    "properties": {
      "ph": {"type": "number", "minimum": 0, "maximum": 14},
      "temperature": {"type": "number", "unit": "kelvin"},
      "measured_by": {"type": "string"},
      "comment": {"type": "string"}
    },
    "required": ["ph", "measured_by"]
  }
}
```

Press **Register**.

## 2. Register the lab

Open **Tenants** and press **Register tenant**.

1. *Name*: `Wet lab`.
2. *Members*: `lena`. Only members can answer for the lab.
3. Under *Capabilities*, tick `ph / glass_electrode`.
4. Tick **Answered by people**.
5. *Instructions*: `Calibrate with buffer 7 first.`
6. Press **Register**.

The lab can already answer requests: without a form of its own it gets
one generated from the result schema. The next two steps give it a form
you can change.

## 3. Generate its result form

1. In the list of tenants, click **Wet lab**.
2. Under *Forms*, in the row `ph / glass_electrode`, press **Generate** in
   the column *Result form*.
3. The dialog shows the form: a number *Ph* between 0 and 14, a
   *Temperature* in kelvin, *Measured by* and a *Comment*. Press **Save**.

The form opens in the form builder. Select the field *Ph*, change its
*Label* to `pH`, and press **Save form**.

## 4. Tell the lab to use it

Open **Tenants** again and press **Answering** in the row of *Wet lab*.
Under *Result form*, select `Wet lab: result of ph / glass_electrode` and
press **Save**.

## 5. Ask and answer

As `admin` (or as `ada`): **Requests**, **New request**, capability
`ph / glass_electrode`, *Sample* `Buffer B-2`, **Post request**.

As `lena`: open **Tasks** and select `ph / glass_electrode`. The
instructions are shown above the form. Enter a *pH* of `7.02` and
*Measured by* `lena`, and press **Post result**.

Try leaving *pH* empty or entering `15`: the form refuses it, and so would
the server if the form let it through, because the result is checked
against the capability's schema as well.

## What you have seen

* A tenant can be a lab with members instead of a program.
* Its forms follow from its spec: what it offers and within which limits.
* A generated form is an ordinary form that you can edit.

A lab can also answer with a process of its own (book the instrument,
measure, upload): see [People and labs](../people-and-labs.md).
