//! Reading BPMN files and checking them before deployment.

mod common;

use common::*;
use finales_bpmn::model::{FormRef, Kind, MultiInstance, ProcessModel, Severity, Timer};

/// A file as Camunda Modeler 5 writes it for Camunda 8, with diagram
/// interchange, an embedded form and the usual Zeebe extensions.
const CAMUNDA_EXPORT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<bpmn:definitions xmlns:bpmn="http://www.omg.org/spec/BPMN/20100524/MODEL" xmlns:bpmndi="http://www.omg.org/spec/BPMN/20100524/DI" xmlns:dc="http://www.omg.org/spec/DD/20100524/DC" xmlns:zeebe="http://camunda.org/schema/zeebe/1.0" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:di="http://www.omg.org/spec/DD/20100524/DI" xmlns:modeler="http://camunda.org/schema/modeler/1.0" id="Definitions_0x1" targetNamespace="http://bpmn.io/schema/bpmn" exporter="Camunda Modeler" exporterVersion="5.28.0" modeler:executionPlatform="Camunda Cloud" modeler:executionPlatformVersion="8.6.0">
  <bpmn:process id="electrolyte-order" name="Electrolyte order" isExecutable="true">
    <bpmn:extensionElements>
      <zeebe:userTaskForm id="UserTaskForm_1">{"components":[{"type":"textfield","key":"reason","label":"Reason"}],"type":"default","id":"Form_1"}</zeebe:userTaskForm>
    </bpmn:extensionElements>
    <bpmn:startEvent id="StartEvent_1" name="Order requested">
      <bpmn:extensionElements><zeebe:formDefinition formId="order-request" /></bpmn:extensionElements>
      <bpmn:outgoing>Flow_1</bpmn:outgoing>
    </bpmn:startEvent>
    <bpmn:sequenceFlow id="Flow_1" sourceRef="StartEvent_1" targetRef="Activity_approve" />
    <bpmn:userTask id="Activity_approve" name="Approve order">
      <bpmn:extensionElements>
        <zeebe:userTask />
        <zeebe:formDefinition formKey="camunda-forms:bpmn:UserTaskForm_1" />
        <zeebe:assignmentDefinition candidateGroups="lab-managers" />
        <zeebe:taskSchedule dueDate="=now()" />
      </bpmn:extensionElements>
      <bpmn:incoming>Flow_1</bpmn:incoming>
      <bpmn:outgoing>Flow_2</bpmn:outgoing>
    </bpmn:userTask>
    <bpmn:exclusiveGateway id="Gateway_1" name="Approved?" default="Flow_no">
      <bpmn:incoming>Flow_2</bpmn:incoming>
      <bpmn:outgoing>Flow_yes</bpmn:outgoing>
      <bpmn:outgoing>Flow_no</bpmn:outgoing>
    </bpmn:exclusiveGateway>
    <bpmn:sequenceFlow id="Flow_2" sourceRef="Activity_approve" targetRef="Gateway_1" />
    <bpmn:sequenceFlow id="Flow_yes" name="yes" sourceRef="Gateway_1" targetRef="Activity_mix">
      <bpmn:conditionExpression xsi:type="bpmn:tFormalExpression">=approved = true</bpmn:conditionExpression>
    </bpmn:sequenceFlow>
    <bpmn:sequenceFlow id="Flow_no" name="no" sourceRef="Gateway_1" targetRef="Event_end" />
    <bpmn:serviceTask id="Activity_mix" name="Formulate electrolyte">
      <bpmn:extensionElements>
        <zeebe:taskDefinition type="finales.request" retries="3" />
        <zeebe:taskHeaders>
          <zeebe:header key="quantity" value="electrolyte" />
          <zeebe:header key="methods" value="flow" />
        </zeebe:taskHeaders>
        <zeebe:ioMapping>
          <zeebe:input source="={formulation: formulation}" target="electrolyte" />
          <zeebe:input source="=volume" target="volume" />
          <zeebe:output source="=result.electrolyte.location" target="vial" />
        </zeebe:ioMapping>
      </bpmn:extensionElements>
      <bpmn:incoming>Flow_yes</bpmn:incoming>
      <bpmn:outgoing>Flow_3</bpmn:outgoing>
      <bpmn:multiInstanceLoopCharacteristics isSequential="true">
        <bpmn:extensionElements>
          <zeebe:loopCharacteristics inputCollection="=batches" inputElement="formulation" outputCollection="vials" outputElement="=vial" />
        </bpmn:extensionElements>
      </bpmn:multiInstanceLoopCharacteristics>
    </bpmn:serviceTask>
    <bpmn:sequenceFlow id="Flow_3" sourceRef="Activity_mix" targetRef="Event_end" />
    <bpmn:endEvent id="Event_end" name="Done">
      <bpmn:incoming>Flow_no</bpmn:incoming>
      <bpmn:incoming>Flow_3</bpmn:incoming>
    </bpmn:endEvent>
    <bpmn:textAnnotation id="TextAnnotation_1"><bpmn:text>Budget owner decides</bpmn:text></bpmn:textAnnotation>
    <bpmn:association id="Association_1" sourceRef="Activity_approve" targetRef="TextAnnotation_1" />
  </bpmn:process>
  <bpmndi:BPMNDiagram id="BPMNDiagram_1">
    <bpmndi:BPMNPlane id="BPMNPlane_1" bpmnElement="electrolyte-order">
      <bpmndi:BPMNShape id="StartEvent_1_di" bpmnElement="StartEvent_1"><dc:Bounds x="152" y="102" width="36" height="36" /></bpmndi:BPMNShape>
      <bpmndi:BPMNEdge id="Flow_1_di" bpmnElement="Flow_1"><di:waypoint x="188" y="120" /><di:waypoint x="240" y="120" /></bpmndi:BPMNEdge>
    </bpmndi:BPMNPlane>
  </bpmndi:BPMNDiagram>
</bpmn:definitions>"#;

#[test]
fn reads_a_camunda_modeler_export() {
    let m = ProcessModel::parse(CAMUNDA_EXPORT).unwrap();
    assert_eq!(m.id, "electrolyte-order");
    assert_eq!(m.name.as_deref(), Some("Electrolyte order"));
    assert!(m.executable);
    assert_eq!(
        m.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["StartEvent_1", "Activity_approve", "Gateway_1", "Activity_mix", "Event_end"]
    );

    let start = m.manual_start().unwrap();
    assert_eq!(start.start_form, Some(FormRef::Linked("order-request".into())));
    assert_eq!(start.outgoing, ["Flow_1"]);

    let Kind::UserTask { form, candidate_groups, assignee, due_date, .. } = &m.node("Activity_approve").unwrap().kind
    else {
        panic!("not a user task")
    };
    assert!(matches!(form, Some(FormRef::Embedded(json)) if json.contains("\"reason\"")));
    assert_eq!(candidate_groups.as_deref(), Some("lab-managers"));
    assert_eq!(assignee, &None);
    assert_eq!(due_date.as_deref(), Some("=now()"));

    let gateway = m.node("Gateway_1").unwrap();
    assert_eq!(gateway.kind, Kind::ExclusiveGateway);
    assert_eq!(gateway.default_flow.as_deref(), Some("Flow_no"));
    assert_eq!(gateway.outgoing, ["Flow_yes", "Flow_no"]);
    assert_eq!(m.flow("Flow_yes").unwrap().condition.as_deref(), Some("=approved = true"));

    let mix = m.node("Activity_mix").unwrap();
    assert_eq!(
        mix.kind,
        Kind::CapabilityTask {
            quantity: "electrolyte".into(),
            methods: vec!["flow".into()],
            result_variable: None,
            terms: Vec::new()
        }
    );
    assert_eq!(mix.inputs.len(), 2);
    assert_eq!(mix.inputs[0].target, "electrolyte");
    assert_eq!(mix.outputs[0].source, "=result.electrolyte.location");
    assert_eq!(
        mix.multi,
        Some(MultiInstance {
            sequential: true,
            input_collection: "=batches".into(),
            input_element: Some("formulation".into()),
            output_collection: Some("vials".into()),
            output_element: Some("=vial".into()),
        })
    );
    assert_eq!(m.node("Event_end").unwrap().incoming, ["Flow_no", "Flow_3"]);
    assert_eq!(m.requested_capabilities().len(), 1);
    assert!(m.lint().is_empty(), "{:?}", m.lint());
}

#[test]
fn reads_models_that_use_a_default_namespace() {
    let xml = r#"<definitions xmlns="http://www.omg.org/spec/BPMN/20100524/MODEL" id="d">
        <process id="plain"><startEvent id="s"/><task id="t"/><endEvent id="e"/>
        <sequenceFlow id="f1" sourceRef="s" targetRef="t"/><sequenceFlow id="f2" sourceRef="t" targetRef="e"/></process>
    </definitions>"#;
    let m = ProcessModel::parse(xml).unwrap();
    assert_eq!(m.nodes.len(), 3);
    let problems = m.lint();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].severity, Severity::Warning);
    assert!(problems[0].message.contains("not marked as executable"));
}

#[test]
fn rejects_files_that_are_not_bpmn() {
    for (xml, expected) in [
        ("<html/>", "not a BPMN 2.0 file"),
        ("not xml", "invalid XML"),
        (r#"<definitions xmlns="http://www.omg.org/spec/BPMN/20100524/MODEL"/>"#, "no process"),
    ] {
        let error = ProcessModel::parse(xml).unwrap_err();
        assert!(error.0.contains(expected), "{error}");
    }
    let duplicate = bpmn(r#"<bpmn:task id="a"/><bpmn:task id="a"/>"#);
    assert!(ProcessModel::parse(&duplicate).unwrap_err().0.contains("used more than once"));
}

fn problems(body: &str) -> Vec<(Severity, Option<String>, String)> {
    model(body).lint().into_iter().map(|p| (p.severity, p.element, p.message)).collect()
}

fn has(found: &[(Severity, Option<String>, String)], severity: Severity, element: &str, part: &str) -> bool {
    found.iter().any(|(s, e, m)| *s == severity && e.as_deref().unwrap_or("") == element && m.contains(part))
}

#[test]
fn lint_reports_structural_problems() {
    let found = problems(&format!(
        r#"<bpmn:task id="lonely"/><bpmn:endEvent id="end"/>{}{}"#,
        flow("f1", "ghost", "end", ""),
        flow("f2", "end", "lonely", "")
    ));
    assert!(has(&found, Severity::Error, "", "no start event"), "{found:?}");
    assert!(has(&found, Severity::Error, "f1", "source of this flow (ghost) does not exist"));
    assert!(has(&found, Severity::Error, "end", "cannot have outgoing flows"));
    assert!(has(&found, Severity::Warning, "lonely", "cannot be reached"));
}

#[test]
fn lint_reports_unsupported_elements_with_a_way_forward() {
    let found = problems(
        r#"<bpmn:startEvent id="s"/>
           <bpmn:subProcess id="sub"/><bpmn:inclusiveGateway id="or"/><bpmn:businessRuleTask id="dmn"/>
           <bpmn:serviceTask id="rest"><bpmn:extensionElements><zeebe:taskDefinition type="io.camunda:http-json:1"/></bpmn:extensionElements></bpmn:serviceTask>
           <bpmn:serviceTask id="bare"/>
           <bpmn:endEvent id="err"><bpmn:errorEventDefinition/></bpmn:endEvent>
           <bpmn:startEvent id="tick"><bpmn:timerEventDefinition><bpmn:timeCycle>R/PT1H</bpmn:timeCycle></bpmn:timerEventDefinition></bpmn:startEvent>
           <bpmn:dataObjectReference id="data"/><bpmn:lane id="lane"/>"#,
    );
    assert!(has(&found, Severity::Error, "sub", "use a call activity instead"), "{found:?}");
    assert!(has(&found, Severity::Error, "or", "inclusive gateway"));
    assert!(has(&found, Severity::Error, "dmn", "business rule task"));
    assert!(has(&found, Severity::Error, "rest", "job type \"io.camunda:http-json:1\""));
    assert!(has(&found, Severity::Error, "bare", "without a capability"));
    assert!(has(&found, Severity::Error, "err", "error end event"));
    assert!(has(&found, Severity::Error, "tick", "timer start event"));
    assert!(has(&found, Severity::Error, "lane", "<lane>"));
    assert!(!found.iter().any(|(_, e, _)| e.as_deref() == Some("data")), "data objects are ignored");
}

#[test]
fn lint_checks_expressions_and_configuration() {
    let found = problems(&format!(
        r#"<bpmn:startEvent id="s"/><bpmn:exclusiveGateway id="gw" default="elsewhere"/>
           <bpmn:userTask id="u"><bpmn:extensionElements>
             <zeebe:assignmentDefinition assignee="= lead."/>
             <zeebe:ioMapping><zeebe:input source="= 1 +" target="a"/><zeebe:output source="= x" target="not a name"/></zeebe:ioMapping>
           </bpmn:extensionElements></bpmn:userTask>
           <bpmn:serviceTask id="svc"><bpmn:extensionElements><zeebe:taskDefinition type="finales.request"/></bpmn:extensionElements>
             <bpmn:multiInstanceLoopCharacteristics><bpmn:extensionElements><zeebe:loopCharacteristics inputCollection="items"/></bpmn:extensionElements></bpmn:multiInstanceLoopCharacteristics>
           </bpmn:serviceTask>
           <bpmn:scriptTask id="script"><bpmn:extensionElements><zeebe:script expression="1 + 1" resultVariable=""/></bpmn:extensionElements></bpmn:scriptTask>
           <bpmn:callActivity id="call"/>
           <bpmn:intermediateCatchEvent id="wait"><bpmn:timerEventDefinition><bpmn:timeDuration>30 minutes</bpmn:timeDuration></bpmn:timerEventDefinition></bpmn:intermediateCatchEvent>
           <bpmn:boundaryEvent id="b" attachedToRef="gw"><bpmn:timerEventDefinition><bpmn:timeDate>2026-12-01T09:00:00Z</bpmn:timeDate></bpmn:timerEventDefinition></bpmn:boundaryEvent>
           <bpmn:endEvent id="reply"><bpmn:extensionElements><zeebe:taskDefinition type="finales.result"/></bpmn:extensionElements><bpmn:messageEventDefinition/></bpmn:endEvent>
           {}{}{}"#,
        flow("f1", "s", "gw", ""),
        flow("c1", "gw", "u", "= amount >"),
        flow("c2", "gw", "svc", "")
    ));
    assert!(has(&found, Severity::Error, "gw", "default flow elsewhere does not leave"), "{found:?}");
    assert!(has(&found, Severity::Error, "c1", "condition:"));
    assert!(has(&found, Severity::Warning, "c2", "has no condition"));
    assert!(has(&found, Severity::Error, "u", "assignee:"));
    assert!(has(&found, Severity::Error, "u", "mapping to a:"));
    assert!(has(&found, Severity::Error, "u", "\"not a name\" is not a valid variable name"));
    assert!(has(&found, Severity::Error, "svc", "header \"quantity\" is missing"));
    assert!(has(&found, Severity::Error, "svc", "header \"methods\" is missing"));
    assert!(has(&found, Severity::Error, "svc", "input collection must be an expression"));
    assert!(has(&found, Severity::Error, "script", "script expression must be an expression"));
    assert!(has(&found, Severity::Error, "script", "needs a result variable"));
    assert!(has(&found, Severity::Error, "call", "called process id is missing"));
    assert!(has(&found, Severity::Error, "wait", "not an ISO 8601 duration"));
    assert!(has(&found, Severity::Error, "b", "can only be attached to tasks"));
    assert!(has(&found, Severity::Error, "reply", "not started by a capability request"));
}

#[test]
fn lint_warns_when_a_provider_never_replies() {
    let xml = bpmn_with(
        r#"<bpmn:message id="m" name="finales:conductivity/two_electrode"/>"#,
        &format!(
            r#"<bpmn:startEvent id="s"><bpmn:messageEventDefinition messageRef="m"/></bpmn:startEvent><bpmn:endEvent id="e"/>{}"#,
            flow("f", "s", "e", "")
        ),
    );
    let found = ProcessModel::parse(&xml).unwrap().lint();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Severity::Warning);
    assert!(found[0].message.contains("never posts a result"));
}

#[test]
fn timers_and_messages_are_read_from_event_definitions() {
    let xml = bpmn_with(
        r#"<bpmn:message id="m" name="go"/>"#,
        r#"<bpmn:startEvent id="s"><bpmn:messageEventDefinition messageRef="m"/></bpmn:startEvent>
           <bpmn:intermediateCatchEvent id="date"><bpmn:timerEventDefinition><bpmn:timeDate>2026-12-01T09:00:00Z</bpmn:timeDate></bpmn:timerEventDefinition></bpmn:intermediateCatchEvent>
           <bpmn:receiveTask id="recv" messageRef="m"/>
           <bpmn:intermediateThrowEvent id="milestone"/>"#,
    );
    let m = ProcessModel::parse(&xml).unwrap();
    assert_eq!(m.node("s").unwrap().kind, Kind::MessageStart { message: "go".into() });
    assert!(m.message_start("go").is_some());
    assert_eq!(m.node("date").unwrap().kind, Kind::TimerCatch(Timer::Date("2026-12-01T09:00:00Z".into())));
    assert_eq!(m.node("recv").unwrap().kind, Kind::MessageCatch { message: "go".into(), correlation_key: None });
    assert_eq!(m.node("milestone").unwrap().kind, Kind::Task);
}
