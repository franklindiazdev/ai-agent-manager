import { Component, type ReactNode } from 'react'

interface Props {
  /** What is shown if the children cannot be drawn. */
  instead: ReactNode
  children: ReactNode
}

/** Keeps an error in one part from taking the whole page away. */
export class Fallback extends Component<Props, { failed: boolean }> {
  override state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  override render() {
    return this.state.failed ? this.props.instead : this.props.children
  }
}
