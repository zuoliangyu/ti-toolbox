//! xmltree 之上的一层薄封装：按名字找节点、读写文本、把结果写回磁盘。
//!
//! .cproject / .uvprojx / .projectspec 三种工程文件都是 XML，解析和生成都绕不开
//! 这几个操作。集中在这里，免得每处各写一遍「深度优先找第一个同名节点」。

use std::{fs, path::Path};

use xmltree::{Element, XMLNode};

pub(crate) fn set_element_text(
    element: &mut Element,
    name: &str,
    value: &str,
) -> Result<(), String> {
    let target = find_element_mut(element, name).ok_or_else(|| format!("模板缺少 {name}"))?;
    set_text(target, value);
    Ok(())
}

pub(crate) fn set_text(element: &mut Element, value: &str) {
    element
        .children
        .retain(|node| !matches!(node, XMLNode::Text(_)));
    element.children.insert(0, XMLNode::Text(value.into()));
}

pub(crate) fn text_element(name: &str, value: &str) -> Element {
    let mut element = Element::new(name);
    set_text(&mut element, value);
    element
}

pub(crate) fn find_element_mut<'a>(
    element: &'a mut Element,
    name: &str,
) -> Option<&'a mut Element> {
    if element.name == name {
        return Some(element);
    }
    element.children.iter_mut().find_map(|node| match node {
        XMLNode::Element(child) => find_element_mut(child, name),
        _ => None,
    })
}

pub(crate) fn write_xml(xml: &Element, path: &Path) -> Result<(), String> {
    let mut buffer = Vec::new();
    xml.write_with_config(
        &mut buffer,
        xmltree::EmitterConfig::new()
            .perform_indent(true)
            .write_document_declaration(true),
    )
    .map_err(|error| error.to_string())?;
    fs::write(path, buffer).map_err(|error| error.to_string())
}

pub(crate) fn element_text(element: &Element, name: &str) -> Option<String> {
    find_element(element, name)
        .and_then(Element::get_text)
        .map(|value| value.trim().to_string())
}

pub(crate) fn split_list(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or("")
        .split([';', ','])
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn child_text(element: &Element, name: &str) -> Option<String> {
    element
        .get_child(name)
        .and_then(Element::get_text)
        .map(|value| value.trim().to_string())
}

pub(crate) fn find_element<'a>(element: &'a Element, name: &str) -> Option<&'a Element> {
    if element.name == name {
        return Some(element);
    }
    element.children.iter().find_map(|node| match node {
        XMLNode::Element(child) => find_element(child, name),
        _ => None,
    })
}

pub(crate) fn collect_attribute(
    element: &Element,
    element_name: &str,
    attribute: &str,
    values: &mut Vec<String>,
) {
    if element.name == element_name {
        if let Some(value) = element.attributes.get(attribute) {
            values.push(value.clone());
        }
    }
    for child in &element.children {
        if let XMLNode::Element(child) = child {
            collect_attribute(child, element_name, attribute, values);
        }
    }
}
