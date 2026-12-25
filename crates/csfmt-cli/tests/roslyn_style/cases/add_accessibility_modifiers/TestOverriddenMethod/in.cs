public abstract class TestClass
{
    public abstract string Test { get; }
}

public class Derived : TestClass
{
    override string Test { get; }
}