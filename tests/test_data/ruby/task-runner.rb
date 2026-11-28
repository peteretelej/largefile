require 'set'

module Jobs
  class TaskRunner
    attr_reader :tasks

    def initialize
      @tasks = Set.new
    end

    def add(name)
      @tasks.add(name)
    end

    def self.merge(left, right)
      merged = new
      left.each { |t| merged.add(t) }
      right.each { |t| merged.add(t) }
      merged
    end
  end
end
