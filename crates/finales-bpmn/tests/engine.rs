//! Behaviour of the token engine, element by element.

mod common;

use common::*;
use finales_bpmn::engine::{Engine, EngineError, Instance, InstanceState, Retry, TokenState};
use finales_core::{obj, FromJson, Json, ToJson};

fn j(text: &str) -> Json {
    Json::parse(text).unwrap()
}

const START_END: &str = r#"<bpmn:startEvent id="start"/><bpmn:endEvent id="end"/>"#;

#[test]
fn a_script_task_computes_a_variable_and_the_process_completes() {
    let m = model(&format!(
        r#"{START_END}
        <bpmn:scriptTask id="calc" name="Electrolyte volume">
          <bpmn:extensionElements><zeebe:script expression="= round half up(2 * (batch / 8) * 1.1, 5) + 2" resultVariable="plan.volume"/></bpmn:extensionElements>
        </bpmn:scriptTask>
        {}{}"#,
        flow("f1", "start", "calc", ""),
        flow("f2", "calc", "end", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"batch": 8}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");

    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("plan"), Some(&j(r#"{"volume": 4.2}"#)));
    assert_eq!(host.activated(), ["start", "calc", "end"]);
    assert_eq!(host.flows(), ["f1", "f2"]);
    assert_eq!(host.kinds().first(), Some(&"instance_started"));
    assert_eq!(host.kinds().last(), Some(&"instance_completed"));
    assert!(inst.ended_at.is_some());
}

fn approval_model() -> finales_bpmn::ProcessModel {
    model(&format!(
        r#"{START_END}
        <bpmn:userTask id="review" name="Review order">
          <bpmn:extensionElements>
            <zeebe:formDefinition formId="order-review"/>
            <zeebe:assignmentDefinition assignee="= requester.manager" candidateGroups="lab-managers, finance"/>
            <zeebe:ioMapping><zeebe:input source="= amount * 1.19" target="gross"/></zeebe:ioMapping>
          </bpmn:extensionElements>
        </bpmn:userTask>
        <bpmn:exclusiveGateway id="decision" default="to_reject"/>
        <bpmn:task id="order" name="Place order"/>
        <bpmn:task id="reject" name="Inform requester"/>
        {}{}{}{}{}{}"#,
        flow("f1", "start", "review", ""),
        flow("f2", "review", "decision", ""),
        flow("to_order", "decision", "order", "= approved and amount < 5000"),
        flow("to_reject", "decision", "reject", ""),
        flow("f5", "order", "end", ""),
        flow("f6", "reject", "end", "")
    ))
}

#[test]
fn a_user_task_waits_and_its_form_data_drives_the_gateway() {
    let m = approval_model();
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"amount": 1000, "requester": {"manager": "ada"}}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");

    assert_eq!(inst.state, InstanceState::Active);
    let task = host.tasks[0].clone();
    assert_eq!(task.spec.name, "Review order");
    assert_eq!(task.spec.assignee.as_deref(), Some("ada"));
    assert_eq!(task.spec.candidate_groups, ["lab-managers", "finance"]);
    let token = inst.token(task.token).unwrap();
    assert_eq!(token.state, TokenState::UserTask { task: task.id.clone() });
    assert_eq!(token.locals.get("gross"), Some(&j("1190")));

    Engine::new(&m, &mut host)
        .complete_user_task(&mut inst, task.token, vars(r#"{"approved": true, "note": "ok"}"#))
        .unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("note"), Some(&j(r#""ok""#)));
    assert!(inst.variables.get("gross").is_none(), "input mappings stay local to the task");
    assert!(host.flows().contains(&"to_order"));

    // Declined: the default flow is taken.
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"amount": 1000, "requester": {"manager": "ada"}}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = host.tasks[0].token;
    Engine::new(&m, &mut host).complete_user_task(&mut inst, token, vars(r#"{"approved": false}"#)).unwrap();
    assert!(host.flows().contains(&"to_reject"));
    assert_eq!(inst.state, InstanceState::Completed);
}

#[test]
fn completing_twice_or_the_wrong_thing_is_rejected() {
    let m = approval_model();
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"amount": 1, "requester": {"manager": "ada"}}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = host.tasks[0].token;
    let mut engine = Engine::new(&m, &mut host);
    assert!(matches!(
        engine.complete_request(&mut inst, token, Json::Null, Json::Null),
        Err(EngineError::NotWaiting { expected: "result", actual: "user_task", .. })
    ));
    assert_eq!(engine.complete_user_task(&mut inst, 99, vars("{}")), Err(EngineError::NoSuchToken(99)));
    engine.complete_user_task(&mut inst, token, vars(r#"{"approved": true}"#)).unwrap();
    assert_eq!(engine.complete_user_task(&mut inst, token, vars("{}")), Err(EngineError::NotActive));
}

const MEASURE: &str = r#"
    <bpmn:serviceTask id="measure" name="Measure conductivity">
      <bpmn:extensionElements>
        <zeebe:taskDefinition type="finales.request"/>
        <zeebe:taskHeaders>
          <zeebe:header key="quantity" value="conductivity"/>
          <zeebe:header key="methods" value="two_electrode, molecular_dynamics"/>
          <zeebe:header key="resultVariable" value="measurement"/>
        </zeebe:taskHeaders>
        <zeebe:ioMapping>
          <zeebe:input source="= formulation" target="formulation"/>
          <zeebe:input source="= 273.15 + celsius" target="temperature"/>
        </zeebe:ioMapping>
      </bpmn:extensionElements>
    </bpmn:serviceTask>"#;

#[test]
fn a_capability_task_posts_a_request_and_resumes_with_the_result() {
    let m = model(&format!(
        "{START_END}{MEASURE}{}{}",
        flow("f1", "start", "measure", ""),
        flow("f2", "measure", "end", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [{"fraction": 1.0}], "celsius": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");

    let request = host.requests[0].clone();
    assert_eq!(request.quantity, "conductivity");
    assert_eq!(request.methods, ["two_electrode", "molecular_dynamics"]);
    assert_eq!(request.parameters, j(r#"{"formulation": [{"fraction": 1.0}], "temperature": 298.15}"#));
    assert_eq!(inst.token(request.token).unwrap().state, TokenState::Request { request: request.id.clone() });

    let data = j(r#"{"conductivity": {"values": [0.61], "meta": {"success": true, "rating": 5}}}"#);
    let info = obj! { "uuid" => "res-1", "method" => "two_electrode" };
    Engine::new(&m, &mut host).complete_request(&mut inst, request.token, data.clone(), info).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("measurement"), Some(&data));
}

#[test]
fn output_mappings_select_from_the_result() {
    let task = MEASURE.replace(
        "</zeebe:ioMapping>",
        r#"<zeebe:output source="= result.conductivity.values[1]" target="kappa"/>
           <zeebe:output source="= resultInfo.method" target="used.method"/></zeebe:ioMapping>"#,
    );
    let m =
        model(&format!("{START_END}{task}{}{}", flow("f1", "start", "measure", ""), flow("f2", "measure", "end", "")));
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = host.requests[0].token;
    let data = j(r#"{"conductivity": {"values": [0.61]}}"#);
    Engine::new(&m, &mut host).complete_request(&mut inst, token, data, obj! { "method" => "two_electrode" }).unwrap();
    assert_eq!(inst.variables.get("kappa"), Some(&j("0.61")));
    assert_eq!(inst.variables.get("used"), Some(&j(r#"{"method": "two_electrode"}"#)));
    assert_eq!(
        inst.variables.get("measurement"),
        Some(&j(r#"{"conductivity": {"values": [0.61]}}"#)),
        "a named result variable is always set"
    );

    // Without a named result variable, the output mappings alone decide.
    let unnamed = task.replace(r#"<zeebe:header key="resultVariable" value="measurement"/>"#, "");
    let m = model(&format!(
        "{START_END}{unnamed}{}{}",
        flow("f1", "start", "measure", ""),
        flow("f2", "measure", "end", "")
    ));
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = host.requests[0].token;
    let data = j(r#"{"conductivity": {"values": [0.61]}}"#);
    Engine::new(&m, &mut host).complete_request(&mut inst, token, data, obj! { "method" => "two_electrode" }).unwrap();
    assert_eq!(inst.variables.get("kappa"), Some(&j("0.61")));
    assert!(inst.variables.get("measurement").is_none() && inst.variables.get("measure").is_none());
}

#[test]
fn a_rejected_request_becomes_an_incident_that_can_be_retried() {
    let m = model(&format!(
        "{START_END}{MEASURE}{}{}",
        flow("f1", "start", "measure", ""),
        flow("f2", "measure", "end", "")
    ));
    let mut host = MockHost { reject: Some("/temperature: expected number, got null".into()), ..Default::default() };
    let mut inst = instance(r#"{"formulation": [], "celsius": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");

    assert_eq!(inst.state, InstanceState::Active);
    let token = inst.incidents().next().unwrap().clone();
    let TokenState::Incident { message, retry, .. } = &token.state else { panic!() };
    assert_eq!(message, "the request for conductivity was not accepted: /temperature: expected number, got null");
    assert_eq!(*retry, Retry::Enter);
    assert_eq!(host.open_incidents.len(), 1);
    assert!(host.requests.is_empty());

    Engine::new(&m, &mut host).resolve_incident(&mut inst, token.id).unwrap();
    assert_eq!(host.closed_incidents, [host.open_incidents[0].0.clone()]);
    assert_eq!(host.requests.len(), 1, "the retry posts the request");
    assert_eq!(inst.incidents().count(), 0);
}

#[test]
fn a_gateway_without_a_matching_flow_raises_an_incident_until_the_data_is_fixed() {
    let m = model(&format!(
        r#"{START_END}<bpmn:exclusiveGateway id="gw"/><bpmn:endEvent id="other"/>{}{}{}"#,
        flow("f1", "start", "gw", ""),
        flow("high", "gw", "end", "= rating >= 4"),
        flow("low", "gw", "other", "= rating < 4")
    ));
    let mut host = MockHost::default();
    let mut inst = instance("{}");
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = inst.incidents().next().unwrap().id;
    assert!(host.open_incidents[0].2.contains("no condition of the outgoing flows is true"));

    inst.variables.insert("rating", Json::Int(5));
    Engine::new(&m, &mut host).resolve_incident(&mut inst, token).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert!(host.flows().contains(&"high"));
}

#[test]
fn a_failing_output_mapping_keeps_the_result_for_the_retry() {
    let task = MEASURE.replace(
        "</zeebe:ioMapping>",
        r#"<zeebe:output source="= matches(result.label, pattern)" target="ok"/></zeebe:ioMapping>"#,
    );
    let m =
        model(&format!("{START_END}{task}{}{}", flow("f1", "start", "measure", ""), flow("f2", "measure", "end", "")));
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25, "pattern": "("}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = host.requests[0].token;
    Engine::new(&m, &mut host).complete_request(&mut inst, token, j(r#"{"label": "A1"}"#), Json::Null).unwrap();
    let TokenState::Incident { retry: Retry::Complete(payload), .. } = &inst.token(token).unwrap().state else {
        panic!("expected a completion incident, got {:?}", inst.token(token).unwrap().state)
    };
    assert_eq!(payload.get("result"), Some(&j(r#"{"label": "A1"}"#)));

    inst.variables.insert("pattern", Json::from("^A\\d$"));
    Engine::new(&m, &mut host).resolve_incident(&mut inst, token).unwrap();
    assert_eq!(inst.variables.get("ok"), Some(&Json::Bool(true)));
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(host.requests.len(), 1, "the request is not posted again");
}

#[test]
fn a_parallel_gateway_forks_and_waits_for_all_branches_to_join() {
    let user = |id: &str| format!(r#"<bpmn:userTask id="{id}"/>"#);
    let m = model(&format!(
        r#"{START_END}<bpmn:parallelGateway id="fork"/><bpmn:parallelGateway id="join"/>{}{}{}{}{}{}{}{}"#,
        user("a"),
        user("b"),
        flow("f1", "start", "fork", ""),
        flow("fa", "fork", "a", ""),
        flow("fb", "fork", "b", ""),
        flow("ja", "a", "join", ""),
        flow("jb", "b", "join", ""),
        flow("f9", "join", "end", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance("{}");
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(host.tasks.len(), 2);
    assert_eq!(inst.tokens.len(), 2);

    let (a, b) = (host.tasks[0].token, host.tasks[1].token);
    Engine::new(&m, &mut host).complete_user_task(&mut inst, a, vars(r#"{"a": 1}"#)).unwrap();
    assert_eq!(inst.state, InstanceState::Active, "the join waits for the second branch");
    assert_eq!(inst.joins.get("join").map(Vec::len), Some(1));
    assert!(!host.activated().contains(&"end"));

    Engine::new(&m, &mut host).complete_user_task(&mut inst, b, vars(r#"{"b": 2}"#)).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert!(inst.joins.is_empty());
    assert_eq!(host.activated().iter().filter(|e| **e == "end").count(), 1, "one token continues after the join");
}

fn multi_instance_model(sequential: bool) -> finales_bpmn::ProcessModel {
    let task = MEASURE
        .replace(
            "<zeebe:input source=\"= formulation\" target=\"formulation\"/>",
            "<zeebe:input source=\"= candidate.formulation\" target=\"formulation\"/>",
        )
        .replace(
            "</bpmn:serviceTask>",
            &format!(
                r#"<bpmn:multiInstanceLoopCharacteristics isSequential="{sequential}">
                     <bpmn:extensionElements>
                       <zeebe:loopCharacteristics inputCollection="= candidates" inputElement="candidate"
                           outputCollection="kappas"
                           outputElement="= {{name: candidate.name, kappa: measurement.conductivity.values[1], n: loopCounter}}"/>
                     </bpmn:extensionElements>
                   </bpmn:multiInstanceLoopCharacteristics></bpmn:serviceTask>"#
            ),
        );
    model(&format!("{START_END}{task}{}{}", flow("f1", "start", "measure", ""), flow("f2", "measure", "end", "")))
}

const CANDIDATES: &str = r#"{"celsius": 25, "candidates": [
    {"name": "A", "formulation": [{"fraction": 0.1}]},
    {"name": "B", "formulation": [{"fraction": 0.2}]},
    {"name": "C", "formulation": [{"fraction": 0.3}]}]}"#;

fn result_for(request: &Request) -> Json {
    let fraction = request.parameters["formulation"][0]["fraction"].as_f64().unwrap();
    obj! { "conductivity" => obj! { "values" => vec![fraction * 10.0] } }
}

#[test]
fn parallel_multi_instance_requests_everything_at_once_and_collects_in_order() {
    let m = multi_instance_model(false);
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(CANDIDATES);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(host.requests.len(), 3);
    assert_eq!(inst.tokens.len(), 4, "one body token and three iterations");

    // Results arrive out of order; the collection keeps the input order.
    for i in [2, 0, 1] {
        let request = host.requests[i].clone();
        Engine::new(&m, &mut host)
            .complete_request(&mut inst, request.token, result_for(&request), Json::Null)
            .unwrap();
    }
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(
        inst.variables.get("kappas"),
        Some(&j(r#"[{"name":"A","kappa":1,"n":1},{"name":"B","kappa":2,"n":2},{"name":"C","kappa":3,"n":3}]"#))
    );
    assert!(inst.variables.get("measurement").is_none(), "iteration results stay in the iteration scope");
}

#[test]
fn sequential_multi_instance_runs_one_iteration_at_a_time() {
    let m = multi_instance_model(true);
    let mut host = MockHost::default();
    let mut inst = instance(CANDIDATES);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    for expected in 1..=3 {
        assert_eq!(host.requests.len(), expected);
        let request = host.requests[expected - 1].clone();
        Engine::new(&m, &mut host)
            .complete_request(&mut inst, request.token, result_for(&request), Json::Null)
            .unwrap();
    }
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables["kappas"].as_array().map(Vec::len), Some(3));

    // An empty collection skips the activity.
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"celsius": 25, "candidates": []}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("kappas"), Some(&j("[]")));
    assert!(host.requests.is_empty());
}

#[test]
fn timer_events_wait_until_they_are_fired() {
    let m = model(&format!(
        r#"{START_END}
        <bpmn:intermediateCatchEvent id="settle" name="Let the sample settle">
          <bpmn:timerEventDefinition><bpmn:timeDuration xsi:type="bpmn:tFormalExpression">PT45M</bpmn:timeDuration></bpmn:timerEventDefinition>
        </bpmn:intermediateCatchEvent>{}{}"#,
        flow("f1", "start", "settle", ""),
        flow("f2", "settle", "end", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost { now: 1_000, ..Default::default() };
    let mut inst = instance("{}");
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = inst.tokens[0].clone();
    assert_eq!(
        token.state,
        TokenState::Timer { due: finales_core::Timestamp::from_secs(1_000 + 45 * 60).to_rfc3339() }
    );
    Engine::new(&m, &mut host).fire_timer(&mut inst, token.id, None).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
}

fn boundary_model(interrupting: bool) -> finales_bpmn::ProcessModel {
    model(&format!(
        r#"{START_END}{MEASURE}
        <bpmn:boundaryEvent id="late" attachedToRef="measure" cancelActivity="{interrupting}">
          <bpmn:timerEventDefinition><bpmn:timeDuration>= "P" + string(days) + "D"</bpmn:timeDuration></bpmn:timerEventDefinition>
        </bpmn:boundaryEvent>
        <bpmn:userTask id="escalate" name="Find another lab"/>{}{}{}{}"#,
        flow("f1", "start", "measure", ""),
        flow("f2", "measure", "end", ""),
        flow("f3", "late", "escalate", ""),
        flow("f4", "escalate", "end", "")
    ))
}

#[test]
fn an_interrupting_boundary_timer_cancels_the_request_and_takes_over() {
    let m = boundary_model(true);
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25, "days": 2}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = inst.tokens[0].clone();
    assert_eq!(token.boundaries.len(), 1);
    assert_eq!(token.boundaries[0].due, finales_core::Timestamp::from_secs(2 * 86_400).to_rfc3339());

    Engine::new(&m, &mut host).fire_timer(&mut inst, token.id, Some("late")).unwrap();
    assert_eq!(host.canceled, [host.requests[0].id.clone()]);
    assert_eq!(host.tasks.len(), 1);
    assert_eq!(host.tasks[0].element, "escalate");
    assert_eq!(inst.tokens.len(), 1);
    // The late result no longer has a token to resume.
    assert!(Engine::new(&m, &mut host).complete_request(&mut inst, token.id, Json::Null, Json::Null).is_err());
}

#[test]
fn a_non_interrupting_boundary_timer_adds_a_path_and_leaves_the_request_open() {
    let m = boundary_model(false);
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25, "days": 2}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = inst.tokens[0].id;
    Engine::new(&m, &mut host).fire_timer(&mut inst, token, Some("late")).unwrap();
    assert!(host.canceled.is_empty());
    assert_eq!(inst.tokens.len(), 2);
    assert!(Engine::new(&m, &mut host).fire_timer(&mut inst, token, Some("late")).is_err(), "it fires once");

    Engine::new(&m, &mut host).complete_request(&mut inst, token, j("{}"), Json::Null).unwrap();
    assert_eq!(inst.state, InstanceState::Active, "the escalation task is still open");
    let escalation = host.tasks[0].token;
    Engine::new(&m, &mut host).complete_user_task(&mut inst, escalation, vars("{}")).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
}

#[test]
fn a_process_that_provides_a_capability_replies_with_its_result() {
    let xml = bpmn_with(
        r#"<bpmn:message id="m1" name="finales:degradationEOL/degradation_workflow"/>"#,
        &format!(
            r#"<bpmn:startEvent id="requested"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:startEvent>
            <bpmn:endEvent id="reply">
              <bpmn:extensionElements>
                <zeebe:taskDefinition type="finales.result"/>
                <zeebe:ioMapping>
                  <zeebe:input source="= parameters.battery_chemistry" target="run_info.chemistry"/>
                  <zeebe:input source="= [1, 2]" target="degradationEOL"/>
                </zeebe:ioMapping>
              </bpmn:extensionElements>
              <bpmn:messageEventDefinition/>
            </bpmn:endEvent>{}"#,
            flow("f1", "requested", "reply", "")
        ),
    );
    let m = finales_bpmn::ProcessModel::parse(&xml).unwrap();
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let (start, quantity, method) = m.capability_start().unwrap();
    assert_eq!((start.id.as_str(), quantity, method), ("requested", "degradationEOL", "degradation_workflow"));

    let mut host = MockHost::default();
    let mut inst = instance(r#"{"parameters": {"battery_chemistry": "NMC"}}"#);
    inst.trigger_request = Some("req-original".into());
    Engine::new(&m, &mut host).start(&mut inst, "requested");
    assert_eq!(inst.state, InstanceState::Completed);
    assert!(inst.replied);
    assert_eq!(
        host.results,
        [("req-original".to_string(), j(r#"{"run_info": {"chemistry": "NMC"}, "degradationEOL": [1, 2]}"#))]
    );

    // A rejected result is an incident, not a silent loss.
    let mut host = MockHost { reject: Some("/degradationEOL/0: expected object".into()), ..Default::default() };
    let mut inst = instance(r#"{"parameters": {}}"#);
    inst.trigger_request = Some("req-original".into());
    Engine::new(&m, &mut host).start(&mut inst, "requested");
    assert_eq!(inst.state, InstanceState::Active);
    assert!(host.open_incidents[0].2.starts_with("the result was not accepted"));
    assert!(!inst.replied);
}

#[test]
fn a_call_activity_starts_a_child_and_takes_its_variables_back() {
    let m = model(&format!(
        r#"{START_END}
        <bpmn:callActivity id="characterise" name="Characterise cell">
          <bpmn:extensionElements>
            <zeebe:calledElement processId="= subprocess" propagateAllChildVariables="false"/>
            <zeebe:ioMapping>
              <zeebe:input source="= cells[1]" target="cell"/>
              <zeebe:output source="= eol" target="prediction.eol"/>
            </zeebe:ioMapping>
          </bpmn:extensionElements>
        </bpmn:callActivity>{}{}"#,
        flow("f1", "start", "characterise", ""),
        flow("f2", "characterise", "end", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"subprocess": "cycle-and-predict", "cells": [{"id": "c1"}]}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let (child, process, variables, token) = host.children[0].clone();
    assert_eq!(process, "cycle-and-predict");
    assert_eq!(variables.get("cell"), Some(&j(r#"{"id": "c1"}"#)));
    assert!(variables.contains_key("cells"), "parent variables are passed on by default");
    assert_eq!(inst.token(token).unwrap().state, TokenState::Child { instance: child });

    Engine::new(&m, &mut host).complete_child(&mut inst, token, vars(r#"{"eol": 812, "scratch": true}"#)).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("prediction"), Some(&j(r#"{"eol": 812}"#)));
    assert!(inst.variables.get("scratch").is_none());

    let mut host = MockHost::default();
    let mut inst = instance(r#"{"subprocess": "missing", "cells": []}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(host.open_incidents[0].2, "the process missing could not be started: no such process");
}

#[test]
fn a_terminate_end_event_cancels_everything_else() {
    let m = model(&format!(
        r#"<bpmn:startEvent id="start"/><bpmn:parallelGateway id="fork"/>{MEASURE}
        <bpmn:userTask id="abort" name="Abort campaign"/>
        <bpmn:endEvent id="stop"><bpmn:terminateEventDefinition/></bpmn:endEvent>
        <bpmn:endEvent id="end"/>{}{}{}{}{}"#,
        flow("f1", "start", "fork", ""),
        flow("f2", "fork", "measure", ""),
        flow("f3", "fork", "abort", ""),
        flow("f4", "abort", "stop", ""),
        flow("f5", "measure", "end", "")
    ));
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"formulation": [], "celsius": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let abort = host.tasks[0].token;
    Engine::new(&m, &mut host).complete_user_task(&mut inst, abort, vars("{}")).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(host.canceled, [host.requests[0].id.clone()]);
}

#[test]
fn cancelling_an_instance_withdraws_what_it_was_waiting_for() {
    let m = approval_model();
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"amount": 1, "requester": {"manager": "ada"}}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    Engine::new(&m, &mut host).cancel(&mut inst, "no longer needed").unwrap();
    assert_eq!(inst.state, InstanceState::Canceled);
    assert_eq!(host.canceled, [host.tasks[0].id.clone()]);
    assert!(inst.tokens.is_empty());
    assert_eq!(Engine::new(&m, &mut host).cancel(&mut inst, "again"), Err(EngineError::NotActive));
}

#[test]
fn a_message_catch_event_waits_for_its_correlated_message() {
    let xml = bpmn_with(
        r#"<bpmn:message id="m1" name="sample-arrived">
             <bpmn:extensionElements><zeebe:subscription correlationKey="= sample.id"/></bpmn:extensionElements>
           </bpmn:message>"#,
        &format!(
            r#"{START_END}<bpmn:intermediateCatchEvent id="arrival"><bpmn:messageEventDefinition messageRef="m1"/></bpmn:intermediateCatchEvent>{}{}"#,
            flow("f1", "start", "arrival", ""),
            flow("f2", "arrival", "end", "")
        ),
    );
    let m = finales_bpmn::ProcessModel::parse(&xml).unwrap();
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"sample": {"id": "S-17"}}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let token = inst.tokens[0].clone();
    assert_eq!(token.state, TokenState::Message { name: "sample-arrived".into(), correlation: Some("S-17".into()) });
    Engine::new(&m, &mut host).deliver_message(&mut inst, token.id, vars(r#"{"received_by": "lena"}"#)).unwrap();
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("received_by"), Some(&j(r#""lena""#)));
}

#[test]
fn a_loop_that_never_waits_is_stopped_with_an_incident() {
    let m = model(&format!(
        r#"{START_END}<bpmn:exclusiveGateway id="again" default="back"/>
        <bpmn:scriptTask id="count"><bpmn:extensionElements><zeebe:script expression="= n + 1" resultVariable="n"/></bpmn:extensionElements></bpmn:scriptTask>{}{}{}{}"#,
        flow("f1", "start", "count", ""),
        flow("f2", "count", "again", ""),
        flow("done", "again", "end", "= n < 0"),
        flow("back", "again", "count", "")
    ));
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"n": 0}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(inst.state, InstanceState::Active);
    assert!(host.open_incidents[0].2.contains("endless loop"));
    assert!(inst.variables["n"].as_i64().unwrap() > 1000);
}

#[test]
fn a_bounded_loop_runs_to_completion() {
    let m = model(&format!(
        r#"{START_END}<bpmn:exclusiveGateway id="again" default="back"/>
        <bpmn:scriptTask id="count"><bpmn:extensionElements><zeebe:script expression="= n + 1" resultVariable="n"/></bpmn:extensionElements></bpmn:scriptTask>{}{}{}{}"#,
        flow("f1", "start", "count", ""),
        flow("f2", "count", "again", ""),
        flow("done", "again", "end", "= n >= budget"),
        flow("back", "again", "count", "")
    ));
    assert!(m.lint().is_empty(), "{:?}", m.lint());
    let mut host = MockHost::default();
    let mut inst = instance(r#"{"n": 0, "budget": 25}"#);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    assert_eq!(inst.state, InstanceState::Completed);
    assert_eq!(inst.variables.get("n"), Some(&j("25")));
}

#[test]
fn a_waiting_instance_survives_being_stored_and_loaded() {
    let m = multi_instance_model(false);
    let mut host = MockHost::default();
    let mut inst = instance(CANDIDATES);
    Engine::new(&m, &mut host).start(&mut inst, "start");
    let request = host.requests[0].clone();
    Engine::new(&m, &mut host).complete_request(&mut inst, request.token, result_for(&request), Json::Null).unwrap();

    let stored = inst.to_json().to_compact();
    let mut loaded = Instance::from_json(&Json::parse(&stored).unwrap()).unwrap();
    assert_eq!(loaded, inst);

    for request in host.requests.clone().iter().skip(1) {
        Engine::new(&m, &mut host)
            .complete_request(&mut loaded, request.token, result_for(request), Json::Null)
            .unwrap();
    }
    assert_eq!(loaded.state, InstanceState::Completed);

    // Incident state, including its retry payload, round-trips too.
    let state =
        TokenState::Incident { incident: "i".into(), message: "m".into(), retry: Retry::Complete(vars(r#"{"a": 1}"#)) };
    assert_eq!(TokenState::from_json(&state.to_json()).unwrap(), state);
}

#[test]
fn request_terms_and_the_schedule_step() {
    // The headers of a request task set its priority, budget and
    // allocation; a schedule task tells the requester what was booked.
    let body = format!(
        r#"<bpmn:startEvent id="start"><bpmn:messageEventDefinition messageRef="m" /></bpmn:startEvent>
           <bpmn:serviceTask id="ask">
             <bpmn:extensionElements>
               <zeebe:taskDefinition type="finales.request" />
               <zeebe:taskHeaders>
                 <zeebe:header key="quantity" value="density" />
                 <zeebe:header key="methods" value="pycnometry" />
                 <zeebe:header key="priority" value="= if rush then &quot;urgent&quot; else &quot;normal&quot;" />
                 <zeebe:header key="budget" value="250" />
                 <zeebe:header key="award" value="cheapest" />
                 <zeebe:header key="offersFor" value="PT10M" />
               </zeebe:taskHeaders>
             </bpmn:extensionElements>
           </bpmn:serviceTask>
           <bpmn:serviceTask id="tell">
             <bpmn:extensionElements>
               <zeebe:taskDefinition type="finales.schedule" />
               <zeebe:taskHeaders>
                 <zeebe:header key="resource" value="Bench 3" />
                 <zeebe:header key="bookedFrom" value="= slot.from" />
                 <zeebe:header key="expectedAt" value="= slot.done" />
                 <zeebe:header key="note" value="= null" />
               </zeebe:taskHeaders>
             </bpmn:extensionElements>
           </bpmn:serviceTask>
           <bpmn:endEvent id="end" />
           {}{}{}"#,
        flow("f1", "start", "ask", ""),
        flow("f2", "ask", "tell", ""),
        flow("f3", "tell", "end", "")
    );
    let m = finales_bpmn::ProcessModel::parse(&bpmn_with(
        r#"<bpmn:message id="m" name="finales:density/pycnometry" />"#,
        &body,
    ))
    .unwrap();
    let mut host = MockHost::default();
    let mut inst =
        instance(r#"{"rush": true, "slot": {"from": "2026-12-01T09:00:00Z", "done": "2026-12-02T12:00:00Z"}}"#);
    inst.trigger_request = Some("req-outer".into());
    Engine::new(&m, &mut host).start(&mut inst, "start");

    assert_eq!(host.requests.len(), 1);
    assert_eq!(
        host.requests[0].terms,
        obj! { "priority" => "urgent", "budget" => "250", "award" => "cheapest", "offers_for" => "PT10M" }
    );
    let token = host.requests[0].token;
    assert!(host.schedules.is_empty(), "the schedule step comes after the request");
    Engine::new(&m, &mut host).complete_request(&mut inst, token, obj! { "value" => 1 }, Json::Null).unwrap();
    assert_eq!(
        host.schedules,
        vec![(
            "req-outer".to_string(),
            obj! { "resource" => "Bench 3", "booked_from" => "2026-12-01T09:00:00Z", "expected_at" => "2026-12-02T12:00:00Z" }
        )]
    );
    assert_eq!(inst.state, InstanceState::Completed);
    assert!(host.kinds().contains(&"schedule_recorded"));

    // Outside a process that serves a request there is nobody to tell,
    // and misspelt terms are caught before deployment.
    let stray = model(&format!(
        r#"{START_END}
           <bpmn:serviceTask id="tell"><bpmn:extensionElements><zeebe:taskDefinition type="finales.schedule" />
             <zeebe:taskHeaders><zeebe:header key="resource" value="Bench 3" /></zeebe:taskHeaders></bpmn:extensionElements></bpmn:serviceTask>
           <bpmn:serviceTask id="ask"><bpmn:extensionElements><zeebe:taskDefinition type="finales.request" />
             <zeebe:taskHeaders><zeebe:header key="quantity" value="density" /><zeebe:header key="methods" value="pycnometry" />
               <zeebe:header key="priority" value="asap" /><zeebe:header key="offersFor" value="ten minutes" /></zeebe:taskHeaders></bpmn:extensionElements></bpmn:serviceTask>
           {}{}{}"#,
        flow("f1", "start", "tell", ""),
        flow("f2", "tell", "ask", ""),
        flow("f3", "ask", "end", "")
    ));
    let problems = stray.lint();
    let messages: Vec<&str> = problems.iter().map(|p| p.message.as_str()).collect();
    assert!(messages.iter().any(|m| m.contains("not started by a request")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("priority is \"asap\"")), "{messages:?}");
    assert!(messages.iter().any(|m| m.contains("not a duration")), "{messages:?}");
}
